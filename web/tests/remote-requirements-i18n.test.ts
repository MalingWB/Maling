import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import zhCN from '@/locales/zh-CN.json';
import en from '@/locales/en.json';

describe('Multica requirements localization', () => {
  it('uses the requirements product name in both languages', () => {
    expect(i18n.t('remote.taskManagement.title', { lng: 'zh-CN' })).toBe('需求管理');
    expect(i18n.t('conversation.sidebar.remoteTaskManagement', { lng: 'zh-CN' })).toBe('需求管理');
    expect(i18n.t('conversation.sidebar.more', { lng: 'zh-CN' })).toBe('更多');

    expect(i18n.t('remote.taskManagement.title', { lng: 'en' })).toBe('Requirements');
    expect(i18n.t('conversation.sidebar.remoteTaskManagement', { lng: 'en' })).toBe('Requirements');
    expect(i18n.t('conversation.sidebar.more', { lng: 'en' })).toBe('More');
  });

  it('distinguishes task filters, claimable rows and terminal outcomes', () => {
    expect(zhCN.remote.board.filter).toEqual({ all: '全部', queued: '待处理', running: '执行中', finished: '已结束' });
    expect(en.remote.board.filter).toEqual({ all: 'All', queued: 'Pending', running: 'Running', finished: 'Finished' });
    for (const { remote: { board, queue } } of [zhCN, en]) {
      expect(board.status.queued).not.toBe(board.filter.queued);
      // A completed task without a delivery receipt proves only that it ended.
      expect(board.status.completed).toBe(board.filter.finished);
      expect(board.status.failed).not.toBe(board.status.completed);
      expect(board.unavailable).not.toBe(board.empty);
      expect(board.preview).not.toBe(board.execute);
      expect(new Set(Object.values(queue.execution)).size).toBe(3);
      expect(queue.feedback).not.toBe(queue.goal);
      expect(board).not.toHaveProperty('prepare');
    }
  });
});
