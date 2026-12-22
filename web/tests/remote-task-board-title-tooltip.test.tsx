/** @vitest-environment jsdom */
import { expect, it } from 'vitest';
import { byId, group, page, reads, renderPage } from './remote-task-board-fixture';

it('keeps long requirement titles readable without turning the heading into a task action or a native tooltip', async () => {
  const issueTitle = `支付网关回归验证 ${'long-unbroken-reference'.repeat(12)}`;
  reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, issueTitle }] });
  await renderPage();
  const section = byId('remote-group-issue');
  const title = section.querySelector('h2')!;
  expect(title.textContent).toContain(issueTitle);
  expect(title.closest('[title]')).toBeNull();
  expect(title.closest('button')).toBeNull();
  expect(title.closest('.truncate')).toBeNull();
  expect(title.closest('[class*="overflow-wrap:anywhere"], .break-all, .break-words')).not.toBeNull();
  expect(section.contains(byId('remote-prepare-two'))).toBe(true);
});
