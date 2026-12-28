import { LoaderCircle } from 'lucide-react';
import { useCallback, useRef, useState, type CSSProperties, type HTMLAttributes } from 'react';
import { useTranslation } from 'react-i18next';
import { TableVirtuoso } from 'react-virtuoso';
import { readTablePage } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { fileContentStore, tableColumnBytes, tableRowBytes } from './file-content-store';
import { workspaceFileErrorMessage } from '@/lib/workspace-file-errors';
import type { FileWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { TableCellVm, TableFileSnapshotVm, TablePageVm } from '@/types';

/** Rows kept in memory at once; beyond it the viewer jumps to an offset instead of appending. */
export const MAX_LOADED_TABLE_ROWS = 5_000;
const ROW_HEIGHT = 28;

export function formatTableCell(cell: TableCellVm): string {
  switch (cell.kind) {
    case 'text': return cell.value;
    // The stored text: leading zeros, full precision, no thousands separators.
    case 'number': return cell.raw;
    case 'bool': return cell.value ? 'TRUE' : 'FALSE';
    default: return '';
  }
}

type PageState = {
  sheet: string;
  /** Index of the first loaded row in the sheet. */
  startOffset: number;
  rows: TableCellVm[][];
  rowBytes: number;
  columnBytes: number;
  columns: string[];
  truncated: boolean;
  status: 'ready' | 'loading' | 'error';
  error: string | null;
  /** Set when a jump landed past the last row: the previous window is kept. */
  outOfRange: boolean;
};

/**
 * Read-only paged grid for CSV/TSV/XLSX. The snapshot supplies the first page; "加载更多" appends the
 * next page through `read_table_page` with a `(sheet, offset)` cursor. Only loaded rows exist in the
 * WebView, so a million-row file costs the same as a small one; past the window cap the user jumps
 * to an offset instead of growing memory. Rows are virtualised, so the DOM holds one viewport.
 */
export function TableViewer({ resource, snapshot, className }: {
  resource: FileWorkspaceResource;
  snapshot: TableFileSnapshotVm;
  className?: string;
}) {
  const { t } = useTranslation();
  const [page, setPage] = useState<PageState>(() => ({
    sheet: snapshot.table.activeSheet,
    startOffset: 0,
    rows: snapshot.table.rows,
    rowBytes: tableRowBytes(snapshot.table.rows),
    columnBytes: tableColumnBytes(snapshot.table.columns),
    columns: snapshot.table.columns,
    truncated: snapshot.table.truncated,
    status: 'ready',
    error: null,
    outOfRange: false,
  }));
  const [jumpTo, setJumpTo] = useState('');
  const request = useRef(0);

  // The panel keys this window by resource and contentRevision. A lease-only snapshot update
  // changes the credentials for the next request, not the sheet, scroll position or pending read.
  const fetchPage = useCallback(async (sheet: string, offset: number, append: boolean) => {
    const revision = ++request.current;
    setPage((previous) => ({ ...previous, status: 'loading', error: null, outOfRange: false }));
    try {
      const next: TablePageVm = await readTablePage({
        projectId: resource.projectId,
        workspacePath: resource.workspacePath,
        canonicalPath: resource.locator.canonicalPath,
        externalAccessToken: fileContentStore.externalAccessToken(resource.key),
        sheet,
        offset,
        expectedRevision: snapshot.revision,
      });
      if (revision !== request.current) return;
      const rowBytes = tableRowBytes(next.rows);
      const columnBytes = tableColumnBytes(next.columns);
      if (rowBytes + columnBytes > fileContentStore.tableWindowMaxBytes) throw { code: 'workspace-file.table-too-large' };
      setPage((previous) => {
        if (append && previous.sheet === sheet) {
          const wider = next.columns.length > previous.columns.length;
          const mergedColumnBytes = wider ? columnBytes : previous.columnBytes;
          if (previous.rows.length + next.rows.length <= MAX_LOADED_TABLE_ROWS
            && previous.rowBytes + rowBytes + mergedColumnBytes <= fileContentStore.tableWindowMaxBytes) {
            return { ...previous, rows: [...previous.rows, ...next.rows], rowBytes: previous.rowBytes + rowBytes,
              columns: wider ? next.columns : previous.columns, columnBytes: mergedColumnBytes, truncated: next.truncated, status: 'ready' };
          }
          // Roll to the page we already fetched. Its offset is the old window's exclusive end.
        }
        // A jump that lands past the last row returns an empty page: swapping it in would let
        // the offset masquerade as a row count. Keep the loaded window and flag the miss.
        if (offset > 0 && next.rows.length === 0) {
          return { ...previous, status: 'ready', outOfRange: true };
        }
        return { sheet: next.sheet, startOffset: offset, rows: next.rows, rowBytes, columns: next.columns, columnBytes, truncated: next.truncated, status: 'ready', error: null, outOfRange: false };
      });
    } catch (reason) {
      if (revision !== request.current) return;
      setPage((previous) => ({ ...previous, status: 'error', error: workspaceFileErrorMessage(t, reason) }));
    }
  }, [resource, snapshot.revision, t]);

  const loadMore = () => {
    if (page.status === 'loading' || !page.truncated) return;
    void fetchPage(page.sheet, page.startOffset + page.rows.length, true);
  };
  const switchSheet = (sheet: string) => {
    if (sheet === page.sheet) return;
    void fetchPage(sheet, 0, false);
  };
  const jump = () => {
    const target = Number.parseInt(jumpTo, 10);
    if (!Number.isFinite(target) || target < 1) return;
    void fetchPage(page.sheet, target - 1, false);
    setJumpTo('');
  };

  const sheets = snapshot.table.sheets.length > 1 ? snapshot.table.sheets : null;
  const windowFull = page.rows.length >= MAX_LOADED_TABLE_ROWS;
  const endReached = !page.truncated;

  const header = (
    <tr>
      <th className="sticky left-0 z-10 w-12 min-w-12 border-b border-r border-border/60 bg-muted px-2 text-right text-ui-micro font-medium text-muted-foreground" aria-label={t('workspace.filesPanel.tableRowNumber')}>#</th>
      {page.columns.map((column, index) => (
        <th key={`${column}:${index}`} className="min-w-24 max-w-80 truncate whitespace-nowrap border-b border-border/60 bg-muted px-2 text-left text-xs font-medium text-foreground">
          {column || spreadsheetColumn(index)}
        </th>
      ))}
    </tr>
  );

  return (
    <div className={`flex h-full min-h-0 flex-col ${className ?? ''}`} data-table-viewer="true">
      {sheets ? (
        <Tabs value={page.sheet} onValueChange={switchSheet} className="shrink-0 border-b border-border/50 px-2 pt-1">
          <TabsList variant="line" className="h-8">
            {sheets.map((sheet) => (
              <TabsTrigger key={sheet.name} value={sheet.name} className="h-7 max-w-48 px-2 text-xs">
                <span className="truncate">{sheet.name}</span>
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
      ) : null}
      <div className="relative min-h-0 flex-1">
        <TableVirtuoso
          style={{ height: '100%' }}
          data={page.rows}
          initialItemCount={Math.min(page.rows.length, 40)}
          fixedHeaderContent={() => header}
          increaseViewportBy={{ top: ROW_HEIGHT * 10, bottom: ROW_HEIGHT * 10 }}
          components={{ TableRow: TableRow }}
          itemContent={(index) => (
            <>
              <td className="sticky left-0 z-[5] w-12 min-w-12 border-r border-border/40 bg-background px-2 text-right text-ui-micro tabular-nums text-muted-foreground select-none">
                {page.startOffset + index + 1}
              </td>
              {page.rows[index].map((cell, columnIndex) => (
                <td key={columnIndex} className={cellClassName(cell)}>{formatTableCell(cell)}</td>
              ))}
            </>
          )}
        />
        {page.status === 'loading' ? (
          <div className="pointer-events-none absolute inset-x-0 bottom-0 flex justify-center pb-2">
            <span className="flex items-center gap-1.5 rounded-md border border-border/60 bg-popover/95 px-2 py-1 text-xs text-muted-foreground shadow-sm" role="status">
              <LoaderCircle className="size-3.5 animate-spin" />{t('workspace.filesPanel.tableLoading')}
            </span>
          </div>
        ) : null}
        {page.status === 'error' ? (
          <p role="alert" className="absolute inset-x-0 bottom-0 m-2 rounded-md border border-destructive/40 bg-popover/95 px-2 py-1 text-xs text-destructive">{page.error}</p>
        ) : null}
      </div>
      <div className="flex shrink-0 items-center gap-2 border-t border-border/50 px-3 py-1.5 text-ui-micro text-muted-foreground">
        <span>
          {endReached
            ? t('workspace.filesPanel.tableRowsLoaded', { start: page.startOffset + 1, end: page.startOffset + page.rows.length })
            : t('workspace.filesPanel.tableRowsWindow', { start: page.startOffset + 1, end: page.startOffset + page.rows.length })}
        </span>
        {page.outOfRange ? <span role="status">{t('workspace.filesPanel.tableJumpOutOfRange')}</span> : null}
        <span className="flex-1" />
        {!endReached && !windowFull ? (
          <Button size="sm" variant="secondary" className="h-7 px-2 text-xs" disabled={page.status === 'loading'} onClick={loadMore}>
            {t('workspace.filesPanel.tableLoadMore')}
          </Button>
        ) : null}
        {!endReached || page.startOffset > 0 ? (
          <form className="flex items-center gap-1" onSubmit={(event) => { event.preventDefault(); jump(); }}>
            <label className="sr-only" htmlFor="table-jump-row">{t('workspace.filesPanel.tableJumpToRow')}</label>
            <Input id="table-jump-row" className="h-7 w-20 text-xs" inputMode="numeric" value={jumpTo} placeholder={t('workspace.filesPanel.tableJumpToRow')} onChange={(event) => setJumpTo(event.target.value.replace(/[^0-9]/gu, ''))} />
            <Button type="submit" size="sm" variant="ghost" className="h-7 px-2 text-xs" disabled={!jumpTo}>{t('workspace.filesPanel.tableJump')}</Button>
          </form>
        ) : null}
      </div>
    </div>
  );
}

function cellClassName(cell: TableCellVm): string {
  const base = 'max-w-96 truncate whitespace-nowrap border-b border-border/30 px-2 text-xs tabular-nums';
  switch (cell.kind) {
    case 'number': return `${base} text-right`;
    case 'bool': return `${base} font-mono text-muted-foreground`;
    case 'error': return `${base} text-destructive`;
    default: return base;
  }
}

/** TableVirtuoso renders a `<tr>`; keys stay stable so scrolling never re-creates rows. */
function TableRow({ style, ...props }: HTMLAttributes<HTMLTableRowElement> & { style?: CSSProperties }) {
  return <tr {...props} style={style} className="hover:bg-muted/30" />;
}

export function spreadsheetColumn(index: number): string {
  let value = index;
  let label = '';
  do {
    label = String.fromCharCode(65 + (value % 26)) + label;
    value = Math.floor(value / 26) - 1;
  } while (value >= 0);
  return label;
}
