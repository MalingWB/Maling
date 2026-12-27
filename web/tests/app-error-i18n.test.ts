import { describe, expect, it } from 'vitest';
import { displayAppError } from '@/i18n';
import i18n from '@/i18n';

describe('app error i18n', () => {
  it('uses an actionable message for ACP initialization interruption', () => {
    expect(i18n.t('acp.sessionInterrupted', { lng: 'zh-CN' })).toBe('会话发起中断，请重跑该任务');
    expect(i18n.t('acp.sessionInterrupted', { lng: 'en' })).toBe('Session launch was interrupted. Rerun the task.');
  });

  it('renders run mode management section labels', () => {
    expect(i18n.t('runMode.workflowSection', { lng: 'zh-CN' })).toBe('工作流模式');
    expect(i18n.t('runMode.autoSection', { lng: 'zh-CN' })).toBe('AUTO模式');
    expect(i18n.t('runMode.workflowSection', { lng: 'en' })).toBe('Workflow Mode');
    expect(i18n.t('runMode.autoSection', { lng: 'en' })).toBe('AUTO Mode');
  });

  it('localizes the ACP attachment action', () => {
    expect(i18n.t('acp.attachHint', { lng: 'zh-CN' })).toBe('添加附件');
    expect(i18n.t('acp.attachHint', { lng: 'en' })).toBe('Attach files');
  });

  it('renders active ACP prompt config-save guard as a user action', () => {
    const message = displayAppError(i18n.t.bind(i18n), {
      code: 'acp.active-prompt-blocks-config-save',
      params: { workspaceRoot: '/repo' },
    });

    expect(message).toBe('当前有会话正在运行，请先停止会话后再保存配置。');
  });

  it('renders removed conversation workspace errors', () => {
    const message = displayAppError(i18n.t.bind(i18n), {
      code: 'conversation.workspace-not-found',
      params: { projectId: 'missing' },
    });

    expect(message).toBe('找不到该工作空间。');
  });

  it('describes shared Multica conflicts without assuming a task was claimed', () => {
    const error = { code: 'multica.claim-conflict', params: {} };
    expect(displayAppError(i18n.getFixedT('zh-CN'), error)).toBe('操作与 Multica 当前状态冲突，请刷新后重试。');
    expect(displayAppError(i18n.getFixedT('en'), error)).toBe(
      'This action conflicts with the current state in Multica. Refresh and try again.',
    );
  });

  it('explains where to view a remote session that cannot be resumed locally', () => {
    const error = { code: 'multica.node-delivery-unavailable', params: {} };
    expect(displayAppError(i18n.getFixedT('zh-CN'), error)).toBe('此会话无法在本机继续，请前往 Multica 查看对应工作项。');
    expect(displayAppError(i18n.getFixedT('en'), error)).toBe(
      'This session can’t continue on this device. View the related work item in Multica.',
    );
  });

  it('explains the stops that ended a delivery, and a submission the desktop no longer takes', () => {
    for (const [code, zh, en] of [
      ['delivery.released', '已结束本次执行，请到 Multica 确认该节点。', 'This execution has ended. Confirm the node in Multica.'],
      ['delivery.remote_ended', '任务已在 Multica 结束，无需再提交。', 'The task has ended in Multica. There is nothing left to submit.'],
      ['delivery.not_resubmittable', '这份交付不能再提交，请在 Multica 查看结果。', 'This delivery can no longer be submitted. Check its result in Multica.'],
    ] as const) {
      const error = { code, params: {} };
      expect(displayAppError(i18n.getFixedT('zh-CN'), error)).toBe(zh);
      expect(displayAppError(i18n.getFixedT('en'), error)).toBe(en);
    }
  });

  it('names the reason a task input cannot be used', () => {
    const unexpected = displayAppError(i18n.getFixedT('zh-CN'), { code: 'app.unexpected', params: {} });
    const shown = (reason: unknown) => displayAppError(i18n.getFixedT('zh-CN'), { code: 'multica.inputs-unavailable', params: { reason } });
    expect(shown('not_loaded')).toBe('任务输入文件未加载，请刷新后重试。');
    expect(shown('unavailable')).toBe('任务输入文件无法下载，请检查网络或在 Multica 查看附件后重试。');
    expect(shown('too_large')).toBe('任务输入文件超过本机大小上限，无法执行，请在 Multica 处理。');
    expect(shown('unsafe_name')).toBe('任务输入文件名无效，已拒绝下载，请在 Multica 检查附件。');
    expect(displayAppError(i18n.getFixedT('en'), { code: 'multica.inputs-unavailable', params: { reason: 'too_large' } }))
      .toBe('A task input file is larger than this device allows, so the task cannot run. Handle it in Multica.');
    // A reason the catalog does not list reads as any unknown code does, never as a raw key.
    expect(shown('something_new')).toBe(unexpected);
    expect(shown(undefined)).toBe(unexpected);
  });

  it('localizes runtime workspace admission failures', () => {
    const workspacePath = 'D:\\Projects\\missing';
    for (const [code, zh, en] of [
      [
        'workspace.path-not-found',
        `工作空间不存在或已被移动：${workspacePath}。请确认目录位置后重试。`,
        `The workspace does not exist or was moved: ${workspacePath}. Check the folder location and try again.`,
      ],
      [
        'workspace.path-not-directory',
        `工作空间路径不是文件夹：${workspacePath}。请重新选择工作空间。`,
        `The workspace path is not a folder: ${workspacePath}. Select the workspace again.`,
      ],
      [
        'workspace.path-inaccessible',
        `无法访问工作空间：${workspacePath}。请检查磁盘连接、网络位置或目录权限后重试。`,
        `The workspace cannot be accessed: ${workspacePath}. Check the drive, network location, or folder permissions and try again.`,
      ],
    ]) {
      const error = { code, params: { projectId: 'project-1', workspacePath } };
      expect(displayAppError(i18n.getFixedT('zh-CN'), error)).toBe(zh);
      expect(displayAppError(i18n.getFixedT('en'), error)).toBe(en);
    }
  });

  it('renders prompt queue reorder conflicts as recoverable structured errors', () => {
    const conflict = displayAppError(i18n.t.bind(i18n), {
      code: 'conversation.prompt-queue-revision-conflict',
      params: {},
    });
    const invalidOrder = displayAppError(i18n.t.bind(i18n), {
      code: 'conversation.prompt-queue-invalid-order',
      params: {},
    });

    expect(conflict).toBe('待发送顺序已发生变化，请在列表更新后重试。');
    expect(invalidOrder).toBe('待发送顺序无效，请重试。');
  });

  it('localizes execution plan locator conflicts instead of a generic retry', () => {
    const error = {
      code: 'conversation.execution-plan.current-locator-conflict',
      params: { field: 'projectId' },
    };
    expect(displayAppError(i18n.getFixedT('zh-CN'), error)).toBe('当前运行位置已变化。请重新加载后再试。');
    expect(displayAppError(i18n.getFixedT('en'), error)).toBe('The running position changed. Reload and try again.');
  });

  it('does not expose interpolation placeholders when an error has no message parameter', () => {
    const message = displayAppError(i18n.t.bind(i18n), {
      code: 'app.unexpected',
      params: {},
    });

    expect(message).toBe('操作失败，请重试。');
    expect(message).not.toContain('{{message}}');
  });

  it('localizes workflow model-binding option rejection instead of a generic retry', () => {
    const error = {
      code: 'workflow-model-binding.option-unsupported',
      params: {
        executionSlotId: 'slot-direct',
        agentId: 'cursor',
        optionId: 'reasoning',
        value: 'high',
      },
    };
    expect(displayAppError(i18n.getFixedT('zh-CN'), error)).toBe(
      '当前模型不支持这项配置，请重新选择后重试。',
    );
    expect(displayAppError(i18n.getFixedT('en'), error)).toBe(
      'This model does not support that setting. Choose another option and try again.',
    );
  });

  it('localizes scheduled occurrence resume failures', () => {
    for (const [code, zh, en] of [
      ['SCHEDULED_COORDINATOR_UNAVAILABLE', '定时任务运行服务暂不可用，请重试。', 'The scheduled task service is unavailable. Try again.'],
      ['SCHEDULED_NOT_FOUND', '待恢复的定时任务执行已不存在，请刷新后重试。', 'The scheduled run to resume no longer exists. Refresh and try again.'],
      ['SCHEDULED_STORAGE_FAILED', '无法更新定时任务执行状态，请重试。', 'The scheduled run state could not be updated. Try again.'],
    ] as const) {
      expect(displayAppError(i18n.t.bind(i18n), { code, params: {} })).toBe(zh);
      expect(i18n.t(`errors.${code}`, { lng: 'en' })).toBe(en);
    }
  });
});
