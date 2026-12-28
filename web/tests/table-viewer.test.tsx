/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TableViewer, formatTableCell, spreadsheetColumn } from '@/components/workspace/files/TableViewer';
import type { FileWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { TableCellVm, TableFileSnapshotVm, TablePageVm } from '@/types';
import '@/i18n';

const api = vi.hoisted(() => ({ readTablePage: vi.fn() }));
vi.mock('@/api', () => ({ readTablePage: api.readTablePage }));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}

const resource: FileWorkspaceResource = {
  kind: 'file', key: 'file:p:/repo/sales.csv', scopeKey: 'scope', projectId: 'p', workspacePath: null, title: 'sales.csv', attention: false,
  locator: { projectId: 'p', canonicalPath: '/repo/sales.csv', relativePath: 'sales.csv', scope: 'workspace' }, target: null, targetRevision: 0,
};

const snapshot: TableFileSnapshotVm = {
  kind: 'table', locator: resource.locator, name: 'sales.csv',
  revision: { byteLength: 100, modifiedAtNs: '1', contentHash: 'abc' }, mimeType: 'text/csv',
  table: {
    sheets: [{ name: 'Data', columns: ['region', 'units', 'active'], rowCount: null, truncated: false }],
    activeSheet: 'Data',
    columns: ['region', 'units', 'active'],
    rows: [
      [{ kind: 'text', value: 'north' }, { kind: 'number', value: 1200, raw: '1200' }, { kind: 'bool', value: true }],
      [{ kind: 'text', value: 'south' }, { kind: 'number', value: 2.5, raw: '2.5' }, { kind: 'bool', value: false }],
    ],
    offset: 0, totalRows: null, truncated: true,
  },
  externalAccessGrant: null,
};

function rows(start: number, count: number): TableCellVm[][] {
  return Array.from({ length: count }, (_, index) => [{ kind: 'text', value: `row-${start + index}` }, { kind: 'number', value: start + index, raw: String(start + index) }, { kind: 'empty' }]);
}

describe('table viewer', () => {
  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', ResizeObserverStub);
    Element.prototype.scrollTo = () => {};
    // react-virtuoso measures the scroller before rendering rows; jsdom has no layout.
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(480);
    vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(800);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 800, 480));
    vi.spyOn(Element.prototype, 'scrollTo').mockImplementation(() => {});
    api.readTablePage.mockReset();
  });
  afterEach(() => { document.body.replaceChildren(); vi.unstubAllGlobals(); });

  it('formats cells and spreadsheet labels', () => {
    // The stored text wins over any formatting: zip codes, ids and full-precision decimals stay as written.
    expect(formatTableCell({ kind: 'number', value: 1234.5, raw: '1234.5' })).toBe('1234.5');
    expect(formatTableCell({ kind: 'number', value: 7, raw: '007' })).toBe('007');
    expect(formatTableCell({ kind: 'number', value: 0.123456789, raw: '0.123456789' })).toBe('0.123456789');
    expect(formatTableCell({ kind: 'bool', value: true })).toBe('TRUE');
    expect(formatTableCell({ kind: 'empty' })).toBe('');
    expect(formatTableCell({ kind: 'error' })).toBe('');
    expect(spreadsheetColumn(0)).toBe('A');
    expect(spreadsheetColumn(27)).toBe('AB');
  });

  it('renders the first page from the snapshot and appends the next page on demand', async () => {
    api.readTablePage.mockResolvedValue({ sheet: 'Data', columns: ['region', 'units', 'active'], rows: rows(2, 2), offset: 2, totalRows: null, truncated: false } satisfies TablePageVm);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      const headers = Array.from(host.querySelectorAll('th')).map((cell) => cell.textContent?.trim());
      expect(headers).toEqual(['#', 'region', 'units', 'active']);
      expect(host.textContent).toContain('north');
      expect(host.textContent).toContain('1200');
      expect(host.textContent).toContain('已加载第 1–2 行');
      const loadMore = Array.from(host.querySelectorAll<HTMLButtonElement>('button')).find((button) => button.textContent?.includes('加载更多'));
      expect(loadMore).toBeDefined();
      await act(async () => loadMore!.click());
      expect(api.readTablePage).toHaveBeenCalledWith(expect.objectContaining({ canonicalPath: '/repo/sales.csv', sheet: 'Data', offset: 2, expectedRevision: snapshot.revision }));
      await act(async () => { await Promise.resolve(); });
      expect(host.textContent).toContain('row-2');
      expect(host.textContent).toContain('共 4 行');
      expect(Array.from(host.querySelectorAll('button')).some((button) => button.textContent?.includes('加载更多'))).toBe(false);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('keeps the current window and pending append on grant rotation; a new content revision resets both', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    // The file panel keys the viewer by resource + contentRevision, not by lease identity.
    const render = (snap: TableFileSnapshotVm, rev: number) => act(async () => root.render(<TableViewer key={`${resource.key}:${rev}`} resource={resource} snapshot={snap} />));
    const more = () => Array.from(host.querySelectorAll('button')).find(button => button.textContent?.includes('加载更多'))!;
    const next: TablePageVm = { sheet: 'Data', columns: snapshot.table.columns, rows: rows(2, 2), offset: 2, totalRows: null, truncated: true };
    try {
      await render(snapshot, 1);
      let finish!: (page: TablePageVm) => void;
      api.readTablePage.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
      await act(async () => more().click());
      const renewed = { ...snapshot, externalAccessGrant: { token: 'rotated', expiresAtMs: '9999999', permissions: ['read'] } } satisfies TableFileSnapshotVm;
      await render(renewed, 1);
      await act(async () => finish(next));
      expect(host.textContent).toContain('已加载第 1–4 行');
      await render({ ...renewed }, 1);
      expect(host.textContent).toContain('row-3');
      await render({ ...snapshot, table: { ...snapshot.table, rows: rows(100, 1) } }, 2);
      expect(host.textContent).toContain('row-100');
      expect(host.textContent).not.toContain('row-3');
    } finally { await act(async () => root.unmount()); }
  });

  it('advances the window without skipping rows when another page would exceed its byte budget', async () => {
    const { fileContentStore } = await import('@/components/workspace/files/file-content-store');
    const { FALLBACK_WORKSPACE_FILES } = await import('@/components/workspace/workspace-layout');
    fileContentStore.configure({ ...FALLBACK_WORKSPACE_FILES, contentCacheMaxBytes: 4096 });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const heavyRows = (tag: string): TableCellVm[][] => [[{ kind: 'text', value: tag + 'x'.repeat(1400) }]];
    const more = () => Array.from(host.querySelectorAll('button')).find(button => button.textContent?.includes('加载更多'))!;
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={{ ...snapshot, table: { ...snapshot.table, rows: heavyRows('first') } }} />));
      api.readTablePage.mockResolvedValueOnce({ sheet: 'Data', columns: ['A'], rows: heavyRows('second'), truncated: true });
      await act(async () => more().click());
      expect(host.textContent).toContain('已加载第 2–2 行');
      expect(host.textContent).not.toContain('first');
      api.readTablePage.mockResolvedValueOnce({ sheet: 'Data', columns: ['A'], rows: heavyRows('third'), truncated: false });
      await act(async () => more().click());
      expect(api.readTablePage.mock.calls.map(([input]) => input.offset)).toEqual([1, 2]);
      expect(host.textContent).toContain('third');
    } finally { await act(async () => root.unmount()); fileContentStore.configure(FALLBACK_WORKSPACE_FILES); }
  });

  it('requests the current disk revision after the same open resource is refreshed', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const revision = { ...snapshot.revision, contentHash: 'updated' };
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      await act(async () => root.render(<TableViewer resource={resource} snapshot={{ ...snapshot, revision }} />));
      api.readTablePage.mockResolvedValue({ sheet: 'Data', columns: snapshot.table.columns, rows: [], offset: 2, totalRows: null, truncated: false } satisfies TablePageVm);
      const more = Array.from(host.querySelectorAll('button')).find(button => button.textContent?.includes('加载更多'))!;
      await act(async () => more.click());
      expect(api.readTablePage).toHaveBeenCalledWith(expect.objectContaining({ expectedRevision: revision }));
    } finally { await act(async () => root.unmount()); }
  });

  it('adds column labels discovered on the next page of a headerless table', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      const narrow = { ...snapshot, table: { ...snapshot.table, columns: ['A'], rows: [[{ kind: 'number' as const, value: 1, raw: '1' }]] } };
      await act(async () => root.render(<TableViewer resource={resource} snapshot={narrow} />));
      api.readTablePage.mockResolvedValue({ sheet: 'Data', columns: ['A', 'B', 'C'], rows: rows(1, 1), offset: 1, totalRows: null, truncated: false } satisfies TablePageVm);
      const more = Array.from(host.querySelectorAll('button')).find(button => button.textContent?.includes('加载更多'))!;
      await act(async () => more.click());
      expect([...host.querySelectorAll('th')].map(h => h.textContent)).toEqual(['#', 'A', 'B', 'C']);
    } finally { await act(async () => root.unmount()); }
  });

  it('jumps to an offset through the (sheet, offset) cursor instead of appending', async () => {
    api.readTablePage.mockResolvedValue({ sheet: 'Summary', columns: ['k', 'v'], rows: rows(0, 1), offset: 0, totalRows: null, truncated: true } satisfies TablePageVm);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      const input = host.querySelector<HTMLInputElement>('#table-jump-row')!;
      expect(input).not.toBeNull();
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(input, '500');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { input.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
      await act(async () => { await Promise.resolve(); });
      expect(api.readTablePage).toHaveBeenCalledWith(expect.objectContaining({ sheet: 'Data', offset: 499 }));
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('reports a failed page read with the stable backend code and keeps the loaded rows', async () => {
    api.readTablePage.mockRejectedValue({ code: 'workspace-file.table-invalid', params: {} });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      const loadMore = Array.from(host.querySelectorAll<HTMLButtonElement>('button')).find((button) => button.textContent?.includes('加载更多'))!;
      await act(async () => loadMore.click());
      await act(async () => { await Promise.resolve(); });
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('表格已损坏或格式不受支持');
      expect(host.textContent).toContain('north');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('keeps the previous window when a jump lands on an out-of-range empty page', async () => {
    // A jump past the last row returns zero rows: the viewer must not swap the loaded
    // rows for the empty page (which would fake the row count as the offset) and must
    // keep the jump box so the user can go back.
    api.readTablePage.mockResolvedValue({ sheet: 'Data', columns: [], rows: [], offset: 500, totalRows: null, truncated: false } satisfies TablePageVm);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      expect(host.textContent).toContain('已加载第 1–2 行');
      const input = host.querySelector<HTMLInputElement>('#table-jump-row')!;
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(input, '501');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { input.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
      await act(async () => { await Promise.resolve(); });
      expect(api.readTablePage).toHaveBeenCalledWith(expect.objectContaining({ sheet: 'Data', offset: 500 }));
      // The old window stays: loaded rows and the window label are unchanged.
      expect(host.textContent).toContain('north');
      expect(host.textContent).toContain('已加载第 1–2 行');
      expect(host.textContent).not.toContain('共 0 行');
      // The jump entry stays available for another attempt.
      expect(host.querySelector('#table-jump-row')).not.toBeNull();
      // A warning names the failed jump.
      expect(host.querySelector('[role="status"]')?.textContent).toContain('行号超出表格范围');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('hides the jump form only after the last row is loaded', async () => {
    // The jump entry exists while data remains beyond the window; landing on the final
    // page at row 0 (nothing left anywhere) hides the form — there is nowhere to jump back to.
    api.readTablePage.mockResolvedValue({ sheet: 'Data', columns: ['region', 'units', 'active'], rows: rows(0, 2), offset: 0, totalRows: null, truncated: false } satisfies TablePageVm);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      const input = host.querySelector<HTMLInputElement>('#table-jump-row')!;
      expect(input).not.toBeNull();
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(input, '1');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { input.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
      await act(async () => { await Promise.resolve(); });
      expect(host.querySelector('#table-jump-row')).toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('keeps the jump form after a jump lands on the last page away from row 0', async () => {
    // After jumping to the final page the stream ends, but the window starts beyond row 0:
    // the jump entry must stay so the user can go back to earlier rows.
    api.readTablePage.mockResolvedValue({ sheet: 'Data', columns: ['region', 'units', 'active'], rows: rows(4, 2), offset: 4, totalRows: null, truncated: false } satisfies TablePageVm);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<TableViewer resource={resource} snapshot={snapshot} />));
      const input = host.querySelector<HTMLInputElement>('#table-jump-row')!;
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(input, '5');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { input.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
      await act(async () => { await Promise.resolve(); });
      expect(host.querySelector('#table-jump-row')).not.toBeNull();
      expect(host.textContent).toContain('共 6 行');
    } finally {
      await act(async () => root.unmount());
    }
  });
});
