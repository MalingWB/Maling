/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';
import { BrowserSettings } from '@/components/settings/BrowserSettings';
import { CommitSourceMarkerSettings } from '@/components/settings/CommitSourceMarkerSettings';

vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);

const api = vi.hoisted(() => ({
  getCommitSourceMarkerSettings: vi.fn(),
  saveCommitSourceMarkerSettings: vi.fn(),
}));
vi.mock('@/api', () => api);

let host: HTMLDivElement;
let root: Root | undefined;

beforeEach(async () => {
  await i18n.changeLanguage('zh-CN');
});

afterEach(async () => {
  if (root) await act(async () => root?.unmount());
  root = undefined;
  document.body.replaceChildren();
});

/** Renders the two general-settings blocks the way the settings card stacks them. */
async function renderGeneralSettings() {
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  await act(async () => root!.render(
    <>
      <BrowserSettings
        preferences={{
          schemaVersion: 1,
          searchEngine: 'baidu',
          openLocalLinksInBrowser: true,
          openWebLinksInBrowser: false,
        }}
        onChange={() => undefined}
      />
      <CommitSourceMarkerSettings />
    </>,
  ));
  return host;
}

function toggleRows(scope: ParentNode) {
  return [...scope.querySelectorAll<HTMLElement>('[data-settings-toggle-row]')];
}

function switchOf(row: HTMLElement) {
  return row.querySelector<HTMLButtonElement>('[data-slot="switch"]');
}

describe('settings toggle rows', () => {
  it('aligns browser and commit-marker rows on one shared label-left / switch-right structure at full row width', async () => {
    api.getCommitSourceMarkerSettings.mockResolvedValue({ commitSourceMarkerEnabled: true });
    const container = await renderGeneralSettings();
    const rows = toggleRows(container);
    expect(rows).toHaveLength(3); // two browser rows + the commit-marker row

    for (const row of rows) {
      expect(row.classList.contains('w-full')).toBe(true);
      expect(row.classList.contains('justify-between')).toBe(true);
      const label = row.querySelector('label');
      const control = switchOf(row);
      expect(label).not.toBeNull();
      expect(control).not.toBeNull();
      // Title and description sit left and absorb the remaining width.
      expect(row.firstElementChild).toBe(label);
      expect(label!.htmlFor).toBe(control!.id);
      expect(label!.classList.contains('flex-1')).toBe(true);
      expect(label!.classList.contains('min-w-0')).toBe(true);
      // Long text wraps inside the label instead of pushing the control cluster.
      expect(label!.className).toContain('[overflow-wrap:anywhere]');
      // The switch ends the shrink-0 cluster that ends the row.
      const cluster = control!.parentElement!;
      expect(cluster.classList.contains('shrink-0')).toBe(true);
      expect(cluster.lastElementChild).toBe(control);
      expect(row.lastElementChild).toBe(cluster);
      // Accessible name and description stay wired to the visible texts.
      expect(control!.getAttribute('aria-label')).toBe(label!.querySelector('.text-sm')?.textContent);
      expect(control!.getAttribute('aria-describedby')).toBe(`${control!.id}-description`);
      expect(document.getElementById(`${control!.id}-description`)?.textContent)
        .toBe(label!.querySelector('.text-xs')?.textContent);
    }

    // One shared structure means identical row classes across settings blocks.
    expect(new Set(rows.map((row) => row.className)).size).toBe(1);

    // The commit-marker block must not narrow itself below its sibling rows.
    const markerRow = rows.at(-1)!;
    for (let node = markerRow.parentElement; node && node !== container; node = node.parentElement) {
      expect(node.className).not.toMatch(/(?:^|\s)max-w-/);
    }
  });

  it('keeps the switch anchored at the row end while a save is pending', async () => {
    api.getCommitSourceMarkerSettings.mockResolvedValue({ commitSourceMarkerEnabled: false });
    let saved!: (result: { commitSourceMarkerEnabled: boolean }) => void;
    api.saveCommitSourceMarkerSettings.mockReturnValue(new Promise((resolve) => { saved = resolve; }));
    const container = await renderGeneralSettings();
    const markerRow = toggleRows(container).at(-1)!;
    const control = switchOf(markerRow)!;
    const cluster = control.parentElement!;

    await act(async () => control.click());
    const spinner = cluster.querySelector('[role="status"]');
    // The pending indicator joins the right cluster as the switch's left
    // sibling; the switch remains the last element of both the cluster and
    // the row, so its anchored position never shifts while loading.
    expect(spinner?.getAttribute('aria-label')).toBe(i18n.t('common.loading'));
    expect(spinner?.parentElement).toBe(cluster);
    expect(cluster.lastElementChild).toBe(control);
    expect(markerRow.lastElementChild).toBe(cluster);
    expect(control.disabled).toBe(true);

    await act(async () => saved({ commitSourceMarkerEnabled: true }));
    expect(cluster.querySelector('[role="status"]')).toBeNull();
    expect(control.disabled).toBe(false);
    expect(control.getAttribute('aria-checked')).toBe('true');
  });
});
