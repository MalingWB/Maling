import { describe, expect, it, vi } from 'vitest';
import { createDemoApi } from '../../marketing/demo/api';
import { demoPageFromHash } from '../../marketing/demo/routes';
import { demoSidebar } from '../../marketing/demo/fixtures';
import { browserApi } from '../src/api/browser';
import type { ContinueLocalSubmissionRequest, RecordLocalManualCheckRequest, LocalDeliveryReviewRequest, LocalDeliveryRevisionRequest, LocalDeliveryEditReviewRequest, LocalDeliverySupplementReviewRequest, LocalPendingCategory, LocalPendingDraftQuery, LocalPendingQuery, SaveLocalDeliveryEditRequest, SaveLocalDeliveryRevisionRequest, SaveLocalDeliverySupplementRequest, SubmitLocalDeliveryRequest } from '../src/types';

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
    for (const field of ['goal', 'materials', 'requirements', 'feedback']) expect(refund.tasks[0]).not.toHaveProperty(field);
    const locator = { ...scope, registrationId, runtimeId, remoteTaskId: refund.tasks[0].remoteTaskId };
    const preview = await api.previewRemoteQueuedTask(locator);
    expect(preview).toMatchObject({
      ...locator, goal: expect.any(String), materials: expect.arrayContaining([expect.any(String)]),
      requirements: expect.arrayContaining([expect.any(String)]), feedback: expect.any(String),
      content: expect.any(String), canExecute: false,
    });
    await expect(api.previewRemoteQueuedTask({ ...locator, registrationId: 'retired' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.startRemoteQueuedTask({
      locator, projectId: 'default', mode: 'direct', content: preview.content, supplement: '', agentType: 'agent-a',
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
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
    const verify = await api.listLocalPendingSubmissions(query);
    expect(verify).toMatchObject({
      workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime', registrationId: 'demo-registration', category: 'verify',
    });
    expect(verify.nextCursor).toEqual(expect.any(String));
    expect(verify.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-statement',
        operationId: '10000000-0000-4000-8000-000000000001', revision: 2, state: 'unknown', step: 'conclusion',
      }),
    ]);
    const more = await api.listLocalPendingSubmissions({
      ...query, cursor: verify.nextCursor, registrationId: verify.registrationId,
    });
    expect(more.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-reconciliation',
        operationId: '10000000-0000-4000-8000-000000000002', revision: 2, state: 'intent', step: 'upload', field: 'report',
      }),
    ]);
    expect(more.nextCursor).toBeNull();
    const revise = await api.listLocalPendingSubmissions({ ...query, category: 'revise' });
    expect(revise.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-classify',
        operationId: '10000000-0000-4000-8000-000000000003', revision: 2, state: 'not_sent', step: 'upload', field: 'report',
      }),
    ]);
    expect(revise.nextCursor).toBeNull();
    const cont = await api.listLocalPendingSubmissions({ ...query, category: 'continue' });
    expect(cont.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-refund-api',
        operationId: '10000000-0000-4000-8000-000000000004', revision: 3, state: 'ready', step: 'create_defect', ordinal: 0,
      }),
    ]);
    expect(cont.nextCursor).toBeNull();
    await expect(api.listLocalPendingSubmissions({ ...query, workspaceId: 'other' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.listLocalPendingSubmissions({ ...query, bindingGeneration: 1 })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.listLocalPendingSubmissions({ ...query, category: 'bogus' as LocalPendingCategory })).rejects.toMatchObject({ code: 'demo.invalid-query' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: 'bad' })).rejects.toMatchObject({ code: 'demo.invalid-cursor' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: 'demo-pending-v1:revise:1' })).rejects.toMatchObject({ code: 'demo.invalid-cursor' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: 'demo-pending-v1:verify:2' })).rejects.toMatchObject({ code: 'demo.invalid-cursor' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: verify.nextCursor, registrationId: 'stale' }))
      .rejects.toMatchObject({ code: 'demo.resource-not-found' });
    const continueRequest: ContinueLocalSubmissionRequest = {
      locator: {
        workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime',
        registrationId: 'demo-registration', remoteTaskId: 'demo-refund-api',
      },
      operationId: '10000000-0000-4000-8000-000000000004', revision: 3, step: 'create_defect', ordinal: 0,
    };
    await expect(api.continueLocalPendingSubmission(continueRequest))
      .rejects.toEqual({ code: 'delivery.authority_unavailable', params: {} });
    await expect(api.continueLocalPendingSubmission({
      ...continueRequest, locator: { ...continueRequest.locator, workspaceId: 'other' },
    })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.continueLocalPendingSubmission({
      ...continueRequest, locator: { ...continueRequest.locator, bindingGeneration: 1 },
    })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.continueLocalPendingSubmission({
      ...continueRequest, locator: { ...continueRequest.locator, runtimeId: 'retired-runtime' },
    })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.continueLocalPendingSubmission({
      ...continueRequest, locator: { ...continueRequest.locator, registrationId: 'retired-registration' },
    })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    const manualCheckRequest: RecordLocalManualCheckRequest = {
      locator: {
        workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime',
        registrationId: 'demo-registration', remoteTaskId: 'demo-statement',
      },
      operationId: '10000000-0000-4000-8000-000000000001', revision: 2, note: 'Verified manually',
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
  it('rejects local delivery review and submission stubs after validating the locator', async () => {
    const api = createDemoApi();
    const locator = {
      workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime',
      registrationId: 'demo-registration', remoteTaskId: 'demo-statement',
    };
    const unavailable = { code: 'delivery.authority_unavailable', params: {} };
    const reviewRequest: LocalDeliveryReviewRequest = { locator, revision: 3 };
    await expect(api.reviewLocalDeliveryDefects(reviewRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.reviewLocalDeliveryDefects({
        ...reviewRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    await expect(api.confirmLocalDeliveryDefects({ handle: 'handle-1' })).rejects.toEqual(unavailable);
    await expect(api.revokeLocalDeliveryDefects({ handle: 'handle-1' })).rejects.toEqual(unavailable);
    const submitRequest: SubmitLocalDeliveryRequest = { locator, revision: 3, editGeneration: 2 };
    await expect(api.submitLocalDelivery(submitRequest)).rejects.toEqual(unavailable);
    await expect(api.submitLocalDelivery({
      ...submitRequest, locator: { ...locator, workspaceId: 'other' },
    })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.submitLocalDelivery({
      ...submitRequest, locator: { ...locator, runtimeId: 'retired-runtime' },
    })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    const supplementReviewRequest: LocalDeliverySupplementReviewRequest = { locator, revision: 4 };
    await expect(api.reviewLocalDeliverySupplement(supplementReviewRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.reviewLocalDeliverySupplement({
        ...supplementReviewRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    const supplementSaveRequest: SaveLocalDeliverySupplementRequest = {
      locator, handle: 'supplement-handle', delivery: { conclusion: 'pass' },
    };
    await expect(api.saveLocalDeliverySupplement(supplementSaveRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.saveLocalDeliverySupplement({
        ...supplementSaveRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    const revisionReviewRequest: LocalDeliveryRevisionRequest = {
      locator, revision: 4, operationId: '10000000-0000-4000-8000-000000000001',
    };
    await expect(api.reviewLocalDeliveryRevision(revisionReviewRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.reviewLocalDeliveryRevision({
        ...revisionReviewRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    const revisionSaveRequest: SaveLocalDeliveryRevisionRequest = {
      locator, handle: 'revision-handle', changes: { conclusion: 'fail' },
    };
    await expect(api.saveLocalDeliveryRevision(revisionSaveRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.saveLocalDeliveryRevision({
        ...revisionSaveRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    const editReviewRequest: LocalDeliveryEditReviewRequest = { locator, revision: 4, editGeneration: 2 };
    await expect(api.reviewLocalDeliveryEdit(editReviewRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.reviewLocalDeliveryEdit({
        ...editReviewRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    const editSaveRequest: SaveLocalDeliveryEditRequest = {
      locator, revision: 4, editGeneration: 2, changes: { conclusion: 'fail' },
    };
    await expect(api.saveLocalDeliveryEdit(editSaveRequest)).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.saveLocalDeliveryEdit({
        ...editSaveRequest, locator: { ...locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
  });
  it('serves read-only pending drafts matching each item and rejects stale or mismatched identities', async () => {
    const api = createDemoApi();
    const base = {
      workspaceId: 'demo-team', bindingGeneration: 0, registrationId: 'demo-registration',
    };
    const statementQuery: LocalPendingDraftQuery = {
      ...base, remoteTaskId: 'demo-statement', operationId: '10000000-0000-4000-8000-000000000001',
      revision: 2, step: 'conclusion',
    };
    const statement = await api.getLocalPendingDraft(statementQuery);
    expect(statement).toMatchObject({
      remoteTaskId: 'demo-statement', revision: 2, conclusion: 'fail',
      operation: {
        operationId: '10000000-0000-4000-8000-000000000001', revision: 2, mode: 'explicit',
        state: 'unknown', step: 'conclusion',
      },
      reason: expect.any(String), note: expect.any(String),
    });
    expect(statement.fields.map(field => field.kind)).toEqual(expect.arrayContaining(['text', 'number', 'file']));
    expect(statement.fields).toContainEqual({ key: 'report', kind: 'file', value: 'statement-summary.html' });
    expect(statement.attachments).toEqual([expect.objectContaining({ field: 'report', name: expect.any(String), bytes: expect.any(Number) })]);
    expect(statement.defects.length).toBeGreaterThan(0);
    expect(statement.editGeneration).toBe(0);
    expect(statement.manualOnly).toBe(false);

    const reconciliationQuery: LocalPendingDraftQuery = {
      ...base, remoteTaskId: 'demo-reconciliation', operationId: '10000000-0000-4000-8000-000000000002',
      revision: 2, step: 'upload', field: 'report',
    };
    const reconciliation = await api.getLocalPendingDraft(reconciliationQuery);
    expect(reconciliation).toMatchObject({
      remoteTaskId: 'demo-reconciliation', revision: 2, conclusion: 'pass',
      operation: {
        operationId: '10000000-0000-4000-8000-000000000002', revision: 2, mode: 'explicit',
        state: 'intent', step: 'upload', field: 'report',
      },
    });
    expect(reconciliation.reason).toBeUndefined();
    expect(reconciliation.defects).toEqual([]);

    const classifyQuery: LocalPendingDraftQuery = {
      ...base, remoteTaskId: 'demo-classify', operationId: '10000000-0000-4000-8000-000000000003',
      revision: 2, step: 'upload', field: 'report',
    };
    const classify = await api.getLocalPendingDraft(classifyQuery);
    expect(classify).toMatchObject({
      remoteTaskId: 'demo-classify', revision: 2, conclusion: 'fail',
      operation: {
        operationId: '10000000-0000-4000-8000-000000000003', revision: 2, mode: 'explicit',
        state: 'not_sent', step: 'upload', field: 'report',
      },
    });

    const refundQuery: LocalPendingDraftQuery = {
      ...base, remoteTaskId: 'demo-refund-api', operationId: '10000000-0000-4000-8000-000000000004',
      revision: 3, step: 'create_defect', ordinal: 0,
    };
    const refund = await api.getLocalPendingDraft(refundQuery);
    expect(refund).toMatchObject({
      remoteTaskId: 'demo-refund-api', revision: 3, conclusion: 'fail',
      operation: {
        operationId: '10000000-0000-4000-8000-000000000004', revision: 3, mode: 'explicit',
        state: 'ready', step: 'create_defect', ordinal: 0,
      },
      bugIds: ['20000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000002'],
      bugIdCount: 2,
    });

    const conflict = { code: 'delivery.conflict', params: {} };
    await expect(api.getLocalPendingDraft({ ...statementQuery, remoteTaskId: 'unknown-task' })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...statementQuery, operationId: '10000000-0000-4000-8000-000000000099',
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({ ...statementQuery, revision: 3 })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({ ...statementQuery, step: 'upload' })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...reconciliationQuery, field: 'other',
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...reconciliationQuery, step: 'conclusion', field: undefined,
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...reconciliationQuery, ordinal: 0,
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...refundQuery, field: 'report',
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...statementQuery, ordinal: 0,
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...refundQuery, ordinal: 1,
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({
      ...refundQuery, step: 'create_defect', ordinal: undefined,
    })).rejects.toEqual(conflict);
    await expect(api.getLocalPendingDraft({ ...base, ...statementQuery, registrationId: 'stale' }))
      .rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.getLocalPendingDraft({ ...statementQuery, workspaceId: 'other' }))
      .rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.getLocalPendingDraft({ ...statementQuery, bindingGeneration: 1 }))
      .rejects.toMatchObject({ code: 'demo.resource-not-found' });
  });
  it('keeps browser local pending reads explicitly unavailable', async () => {
    await expect(browserApi.listLocalPendingSubmissions({
      workspaceId: 'ws', bindingGeneration: 0, category: 'verify', cursor: null,
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.getLocalPendingDraft({
      workspaceId: 'ws', bindingGeneration: 0, remoteTaskId: 'task',
      operationId: '10000000-0000-4000-8000-000000000001', revision: 2, step: 'conclusion',
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.continueLocalPendingSubmission({
      locator: { workspaceId: 'ws', bindingGeneration: 0, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'task' },
      operationId: '10000000-0000-4000-8000-000000000001', revision: 2, step: 'conclusion',
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.recordLocalManualCheck({
      locator: { workspaceId: 'ws', bindingGeneration: 0, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'task' },
      operationId: '10000000-0000-4000-8000-000000000001', revision: 2, note: 'Verified manually',
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    const deliveryLocator = { workspaceId: 'ws', bindingGeneration: 0, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'task' };
    await expect(browserApi.reviewLocalDeliveryDefects({ locator: deliveryLocator, revision: 2 }))
      .rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.confirmLocalDeliveryDefects({ handle: 'handle-1' }))
      .rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.revokeLocalDeliveryDefects({ handle: 'handle-1' }))
      .rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.submitLocalDelivery({ locator: deliveryLocator, revision: 2, editGeneration: 0 }))
      .rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.reviewLocalDeliverySupplement({ locator: deliveryLocator, revision: 2 }))
      .rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.saveLocalDeliverySupplement({
      locator: deliveryLocator, handle: 'handle-1', delivery: { conclusion: 'pass' },
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.reviewLocalDeliveryRevision({
      locator: deliveryLocator, revision: 2, operationId: '10000000-0000-4000-8000-000000000001',
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.saveLocalDeliveryRevision({
      locator: deliveryLocator, handle: 'handle-1', changes: { conclusion: 'pass' },
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.reviewLocalDeliveryEdit({
      locator: deliveryLocator, revision: 2, editGeneration: 1,
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.saveLocalDeliveryEdit({
      locator: deliveryLocator, revision: 2, editGeneration: 0, changes: { conclusion: 'pass' },
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    await expect(browserApi.startRemoteQueuedTask({
      locator: { workspaceId: 'ws', bindingGeneration: 0, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'task' },
      projectId: 'project', mode: 'direct', content: 'prompt', supplement: '', agentType: 'agent-a',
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
