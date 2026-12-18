/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { listInstalledPlugins } from '@/api';
import { invalidatePluginInventory, usePluginInventory } from '@/lib/plugin-inventory-cache';
import type { InstalledPluginVm } from '@/types';

vi.mock('@/api', () => ({ listInstalledPlugins: vi.fn() }));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function inventory(name: string): InstalledPluginVm[] {
  return [{
    name, displayName: name, pluginId: name, description: '', version: '', assets: [],
    providerId: 'claude-acp', provenance: 'host-inventory', source: 'project',
  }];
}

function Consumer({ scope }: { scope: string }) {
  const snapshot = usePluginInventory(scope);
  return <output>{scope}:{snapshot?.state ?? 'loading'}:{snapshot?.plugins?.[0]?.name}</output>;
}

describe('plugin inventory cache', () => {
  let host: HTMLDivElement;
  let root: Root;
  const reads: { scope: string | null | undefined; resolve: (value: InstalledPluginVm[]) => void; reject: (error: Error) => void }[] = [];
  const calls = () => reads.map(read => read.scope);
  const render = (...scopes: string[]) => act(async () => {
    root.render(scopes.map(scope => <Consumer key={scope} scope={scope} />));
  });
  const eight = Array.from({ length: 8 }, (_, i) => `p${i}`);

  beforeEach(() => {
    host = document.createElement('div');
    root = createRoot(host);
    vi.mocked(listInstalledPlugins).mockImplementation(scope => new Promise((resolve, reject) => {
      reads.push({ scope, resolve, reject });
    }));
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    await act(async () => { for (const read of reads) read.resolve([]); });
    invalidatePluginInventory(null);
    reads.length = 0;
  });

  it('bounds pending scans and admits only the still subscribed scope on release', async () => {
    for (const scope of [...eight, 'p8', 'p9', 'p10']) await render(scope);
    expect(calls()).toEqual(eight);
    expect(host.textContent).toBe('p10:loading:');
    await act(async () => reads[3].resolve([]));
    expect(calls()).toEqual([...eight, 'p10']);
    await act(async () => reads[8].resolve(inventory('latest')));
    expect(host.textContent).toBe('p10:ready:latest');
    await act(async () => { for (const read of reads) read.resolve([]); });
    expect(calls()).toEqual([...eight, 'p10']);
  });

  it('rejoins the original flight when reversing direction without requesting a trailing read', async () => {
    for (const scope of [...eight, 'p8', 'p0']) await render(scope);
    await act(async () => reads[0].resolve(inventory('first')));
    expect(calls().filter(scope => scope === 'p0')).toHaveLength(1);
    expect(host.textContent).toBe('p0:ready:first');
    expect(calls()).toEqual(eight);
  });

  it('reserves a shared slot for a subscribed ready list even when it is the oldest', async () => {
    await render('p0');
    await act(async () => reads[0].resolve(inventory('pinned')));
    for (const scope of eight.slice(1)) await render('p0', scope);
    await render('p0', 'p8');
    expect(calls()).toEqual(eight);
    await act(async () => reads[1].reject(new Error('hidden')));
    expect(calls()).toEqual([...eight, 'p8']);
    await act(async () => invalidatePluginInventory('p0'));
    expect(host.textContent).toContain('p0:loading:pinned');
    expect(calls()).toEqual([...eight, 'p8', 'p0']);
  });

  it('admits a waiting subscriber when a previously visible ready slot is released', async () => {
    await render(...eight);
    await act(async () => { for (const read of reads) read.resolve([]); });
    await render(...eight, 'p8');
    expect(calls()).toEqual(eight);
    await render(...eight.slice(1), 'p8');
    expect(calls()).toEqual([...eight, 'p8']);
    await act(async () => reads[8].resolve(inventory('admitted')));
    expect(host.textContent).toContain('p8:ready:admitted');
  });

  it('does not start a waiting scan when all consumers leave in the same commit', async () => {
    await render(...eight);
    await act(async () => { for (const read of reads) read.resolve([]); });
    await render(...eight, 'p8');
    await render();
    expect(calls()).toEqual(eight);
  });

  it('does not execute an invalidated trailing scan after leaving the scope', async () => {
    await render('A');
    await act(async () => invalidatePluginInventory('A'));
    await render('B');
    await act(async () => reads[0].resolve(inventory('obsolete')));
    expect(calls()).toEqual(['A', 'B']);
    await render('A');
    expect(calls()).toEqual(['A', 'B', 'A']);
    expect(host.textContent).toBe('A:loading:');
  });

  it('rereads once if an invalidated hidden scope is revisited before settlement', async () => {
    await render('A');
    await render('B');
    invalidatePluginInventory('A');
    await render('A');
    expect(calls()).toEqual(['A', 'B']);
    await act(async () => reads[0].resolve(inventory('obsolete')));
    expect(host.textContent).toBe('A:loading:');
    expect(calls()).toEqual(['A', 'B', 'A']);
    await act(async () => reads[2].resolve(inventory('current')));
    expect(host.textContent).toBe('A:ready:current');
  });

  it.each(['success', 'failure'])('fences a stale %s when invalidated at the settlement boundary', async outcome => {
    await render('A');
    await act(async () => reads[0].resolve(inventory('good')));
    await act(async () => invalidatePluginInventory('A'));
    await act(async () => {
      if (outcome === 'success') reads[1].resolve(inventory('obsolete'));
      else reads[1].reject(new Error('obsolete'));
      queueMicrotask(() => invalidatePluginInventory('A'));
    });
    expect(host.textContent).toBe('A:loading:good');
    expect(calls()).toEqual(['A', 'A', 'A']);
    await act(async () => reads[2].resolve(inventory('current')));
    expect(host.textContent).toBe('A:ready:current');
  });
});
