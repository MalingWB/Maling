import { act } from 'react';
import { expect } from 'vitest';
import i18n from '@/i18n';
import type { RunModeManagementTab } from '@/types';

export async function pickRunModeTemplate(host: HTMLElement, tab: RunModeManagementTab, name: string) {
  const label = i18n.t(tab === 'auto' ? 'runMode.autoTemplate' : 'taskList.create.workflowTemplate');
  const trigger = host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
  expect(trigger, label).not.toBeNull();
  await act(async () => trigger!.click());
  const option = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-slot="popover-content"] button'))
    .find(button => button.textContent === name || button.getAttribute('aria-label') === name);
  expect(option, name).toBeDefined();
  await act(async () => option!.click());
}
