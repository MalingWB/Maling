/** @vitest-environment jsdom */
import { act, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { SlashCommandMenu } from '@/components/conversation/SlashCommandMenu';
import { PromptInput, PromptInputTextarea } from '@/components/prompt-kit/prompt-input';
import { useSlashCommandController } from '@/hooks/useSlashCommandController';
import { MENTION_FILE_SEARCH_DEBOUNCE_MS } from '@/hooks/useMentionWorkspaceFiles';
import {
  buildMentionGroups,
  mentionFilesRequest,
  parentMentionView,
  roleSlashItems,
  buildSlashCatalog,
  type SlashCatalogGroup,
} from '@/lib/slash-command';
import type { WorkspaceDirectoryEntryVm, WorkspaceRootRef } from '@/types';

const entry = (relativePath: string, kind: 'file' | 'directory' = 'file'): WorkspaceDirectoryEntryVm => ({
  name: relativePath.split('/').at(-1) ?? relativePath,
  relativePath,
  canonicalPath: `D:/repo/${relativePath}`,
  kind,
  hasChildren: kind === 'directory',
  byteLength: kind === 'file' ? 10 : null,
  modifiedAtNs: null,
});

const api = vi.hoisted(() => ({
  listWorkspaceDirectory: vi.fn(),
  searchWorkspaceFiles: vi.fn(),
}));
vi.mock('@/api/client', () => ({ getRuntimeApi: () => api }));

const labels = { files: 'Files', roles: 'Roles', workspaceRoot: 'Workspace' };
const roleItems = roleSlashItems([{ id: 'pf-dev', name: '开发', summary: 'dev', content: 'role body' }]);
const roleGroup: SlashCatalogGroup[] = [{ id: 'roles', heading: '', items: roleItems }];
const ready = (entries: WorkspaceDirectoryEntryVm[] = []) => ({ status: 'ready' as const, entries });

describe('@ mention groups', () => {
  it('lists categories first and only offers roles when the catalog has them', () => {
    const names = (groups: SlashCatalogGroup[]) => groups.flatMap((group) => group.items.map((item) => item.name));
    const root = { view: { kind: 'root' as const }, query: '', filesAvailable: true, files: ready(), labels };
    expect(names(buildMentionGroups({ ...root, roleItems }))).toEqual(['Files', 'Roles']);
    // Workflow and AUTO pass no roles, so the only category is files.
    expect(names(buildMentionGroups({ ...root, roleItems: [] }))).toEqual(['Files']);
  });

  it('browses one directory level and reports loading, empty and error in place', () => {
    const view = { kind: 'files' as const, path: 'src' };
    const groups = buildMentionGroups({
      view, query: '', roleItems, filesAvailable: true, labels,
      files: ready([entry('src/lib', 'directory'), entry('src/main.ts')]),
    });
    expect(groups).toHaveLength(1);
    expect(groups[0].heading).toBe('src');
    expect(groups[0].items.map((item) => [item.kind, item.name, item.description])).toEqual([
      ['workspace-directory', 'lib', ''],
      ['workspace-file', 'main.ts', 'src'],
    ]);
    const status = (files: Parameters<typeof buildMentionGroups>[0]['files']) =>
      buildMentionGroups({ view, query: '', roleItems, filesAvailable: true, labels, files })[0].status;
    expect(status({ status: 'loading', entries: [] })).toBe('loading');
    expect(status(ready())).toBe('empty');
    expect(status({ status: 'error', entries: [] })).toBe('error');
  });

  it('searches every category for a typed query', () => {
    const groups = buildMentionGroups({
      view: { kind: 'root' }, query: '开', roleItems, filesAvailable: true, labels,
      files: ready([entry('docs/开发.md')]),
    });
    expect(groups.map((group) => [group.heading, group.items.map((item) => item.name)])).toEqual([
      ['Roles', ['开发']],
      ['Files', ['开发.md']],
    ]);
  });

  it('asks for a directory while browsing, a search for a query, and nothing for roles', () => {
    expect(mentionFilesRequest({ kind: 'root' }, '')).toBeNull();
    expect(mentionFilesRequest({ kind: 'files', path: 'src' }, '')).toEqual({ kind: 'directory', path: 'src' });
    expect(mentionFilesRequest({ kind: 'files', path: 'src' }, ' ma ')).toEqual({ kind: 'search', query: 'ma' });
    expect(mentionFilesRequest({ kind: 'roles' }, 'x')).toBeNull();
    expect(parentMentionView({ kind: 'files', path: 'src/lib' })).toEqual({ kind: 'files', path: 'src' });
    expect(parentMentionView({ kind: 'files', path: 'src' })).toEqual({ kind: 'files', path: '' });
    expect(parentMentionView({ kind: 'files', path: '' })).toEqual({ kind: 'root' });
  });
});

const selected = vi.fn().mockReturnValue({ kind: 'added' });
const submit = vi.fn();
const initialRoot = { projectId: 'project-1', workspacePath: 'D:/repo/.wt/a' };
let cleanup = async () => {};
afterEach(async () => {
  await cleanup();
  vi.clearAllMocks();
  api.searchWorkspaceFiles.mockReset();
  api.listWorkspaceDirectory.mockReset();
  vi.useRealTimers();
});

const commandGroup: SlashCatalogGroup = {
  id: 'agent',
  heading: 'Agent',
  items: [{ kind: 'command', id: 'review', name: 'review', description: 'Review' }],
};

function Harness({ roles, initial = '', workspace, contextKey }: {
  roles: SlashCatalogGroup[]; initial?: string; workspace: WorkspaceRootRef; contextKey: string | null;
}) {
  const [input, setInput] = useState(initial);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const slash = useSlashCommandController({
    input,
    contextKey,
    groups: roles,
    onInputChange: setInput,
    textareaRef,
    mention: { root: workspace, labels, onSelectWorkspaceFile: selected },
  });
  const command = slash.committedSlashCommand;
  return (
    <div>
      <PromptInput value={input} onValueChange={setInput}>
        <PromptInputTextarea ref={textareaRef} valuePrefix={command?.prefix} onKeyDown={event => {
          if (!slash.onKeyDown(event) && event.key === 'Enter') submit();
        }} />
      </PromptInput>
      <output>{input}</output>
      <button onClick={() => slash.selectCatalogItem(roleItems[0], input)}>pick role</button>
      {command && <button data-remove-command onClick={slash.removeCommand}>remove command</button>}
      <ul data-open={slash.isOpen}>
        {slash.filteredGroups.map((group) => (
          <li key={group.id} data-heading={group.heading} data-status={group.status}>
            {group.items.map((item) => item.name).join(',')}
          </li>
        ))}
      </ul>
    </div>
  );
}

async function mount(roles: SlashCatalogGroup[] = roleGroup, initial = '') {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  cleanup = async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  };
  const rerender = async (workspace: WorkspaceRootRef, contextKey: string | null = 'agent') => {
    await act(async () => root.render(
      <Harness roles={roles} initial={initial} workspace={workspace} contextKey={contextKey} />,
    ));
  };
  await rerender(initialRoot);
  const textarea = host.querySelector('textarea')!;
  /** Sets the value as typing would, leaving the caret at `caret` (default: the end). */
  const type = async (value: string, caret = value.length) => {
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(textarea, value);
      textarea.setSelectionRange(caret, caret);
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  const press = async (key: string) => {
    const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
    await act(async () => {
      textarea.dispatchEvent(event);
    });
    return event.defaultPrevented;
  };
  const groups = () => [...host.querySelectorAll('li')].map((li) => ({
    heading: li.dataset.heading,
    status: li.dataset.status,
    items: li.textContent,
  }));
  return { host, textarea, type, press, groups, rerender };
}

describe('removing a leading command', () => {
  it.each([
    ['/review ', ''],
    ['/review   args', '  args'],
    ['/review\nnext line', '\nnext line'],
    ['/review，正文', '，正文'],
  ])('preserves the body of %j and returns focus to its start', async (initial, expected) => {
    const { host, textarea } = await mount([commandGroup], initial);
    await act(async () => host.querySelector<HTMLButtonElement>('[data-remove-command]')!.click());
    expect(host.querySelector('output')!.textContent).toBe(expected);
    expect(host.querySelector('[data-remove-command]')).toBeNull();
    expect(document.activeElement).toBe(textarea);
    expect(textarea.selectionStart).toBe(0);
    expect(submit).not.toHaveBeenCalled();
  });
});

describe('inline Skill picker', () => {
  const groups = buildSlashCatalog('Agent', [], [{ name: 'review', description: 'command' }], [
    { name: 'review', description: 'skill', skillSource: './.codebuddy/skills/review' },
  ]);
  it('keeps the chosen Skill distinct from the identically named command', async () => {
    const h = await mount(groups);
    await h.type('/rev');
    expect(h.groups().map(group => group.items)).toEqual(['review', 'review']);
    await h.press('ArrowDown');
    await h.press('Enter');
    expect(h.textarea.value).toBe('〔✦review〕');
    expect(h.host.querySelector('output')!.textContent).toBe('〔✦review@./.codebuddy/skills/review〕');
  });

  it('offers only skills inside prose and preserves both sides of the caret', async () => {
    const h = await mount(groups);
    await h.type('先 /rev 后', 6);
    expect(h.groups().map(group => group.items)).toEqual(['review']);
    await h.press('Enter');
    expect(h.textarea.value).toBe('先 〔✦review〕 后');
    expect(h.host.querySelector('output')!.textContent).toBe('先 〔✦review@./.codebuddy/skills/review〕 后');
  });
});

describe('@ mention navigation', () => {
  it('prepends a toolbar choice without dropping the existing body or requiring a typed query', async () => {
    const { host, textarea } = await mount(roleGroup, 'keep the full draft');
    await act(async () => host.querySelector('button')!.click());
    expect(textarea.value).toBe('@开发 keep the full draft');
    expect(document.activeElement).toBe(textarea);
  });
  it('opens the files category, enters a directory, adds a file and clears the mention', async () => {
    api.listWorkspaceDirectory.mockImplementation(async (_projectId: string, path: string) => (
      path === '' ? [entry('src', 'directory'), entry('README.md')] : [entry('src/main.ts')]
    ));
    const { textarea, type, press, groups } = await mount();
    await type('@');
    expect(groups()).toEqual([{ heading: '', status: undefined, items: 'Files,Roles' }]);

    await press('Enter');
    expect(textarea.value).toBe('@');
    expect(api.listWorkspaceDirectory).toHaveBeenCalledWith({ projectId: 'project-1', workspacePath: 'D:/repo/.wt/a' }, '');
    expect(groups()).toEqual([{ heading: 'Workspace', status: undefined, items: 'src,README.md' }]);

    await press('Enter');
    expect(groups()).toEqual([{ heading: 'src', status: undefined, items: 'main.ts' }]);

    await press('Enter');
    expect(selected).toHaveBeenCalledWith(entry('src/main.ts'));
    expect(textarea.value).toBe('');
  });

  it('goes back one level with Backspace and keeps the @', async () => {
    api.listWorkspaceDirectory.mockResolvedValue([entry('src', 'directory')]);
    const { textarea, type, press, groups } = await mount();
    await type('@');
    await press('ArrowDown');
    await press('Enter');
    expect(groups()[0].items).toBe('开发');

    await press('Backspace');
    expect(textarea.value).toBe('@');
    expect(groups()[0].items).toBe('Files,Roles');
  });

  it('does not submit the bare @ while a directory is loading', async () => {
    api.listWorkspaceDirectory.mockReturnValue(new Promise(() => {}));
    const { textarea, type, press, groups } = await mount();
    await type('@');
    await press('Enter');
    expect(groups()).toEqual([{ heading: 'Workspace', status: 'loading', items: '' }]);

    const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    await act(async () => textarea.dispatchEvent(event));
    expect(event.defaultPrevented).toBe(true);
  });

  it('debounces the search and only publishes the latest response', async () => {
    vi.useFakeTimers();
    let resolveFirst!: (value: unknown) => void;
    api.searchWorkspaceFiles
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve; }))
      .mockImplementationOnce(async () => ({ requestId: 'b', entries: [entry('src/main.ts')], truncated: false }));
    const { type, groups } = await mount([]);
    await type('@m');
    await act(async () => { vi.advanceTimersByTime(MENTION_FILE_SEARCH_DEBOUNCE_MS); });
    await type('@ma');
    await type('@mai');
    await act(async () => { vi.advanceTimersByTime(MENTION_FILE_SEARCH_DEBOUNCE_MS); });
    expect(api.searchWorkspaceFiles).toHaveBeenCalledTimes(2);
    expect(api.searchWorkspaceFiles).toHaveBeenLastCalledWith({ projectId: 'project-1', workspacePath: 'D:/repo/.wt/a' }, 'mai', expect.any(String), 20);
    expect(groups()).toEqual([{ heading: 'Files', status: undefined, items: 'main.ts' }]);

    await act(async () => resolveFirst({ requestId: 'a', entries: [entry('stale.ts')], truncated: false }));
    expect(groups()).toEqual([{ heading: 'Files', status: undefined, items: 'main.ts' }]);
  });
});

describe('inline file mentions', () => {
  const search = () => act(async () => { vi.advanceTimersByTime(MENTION_FILE_SEARCH_DEBOUNCE_MS); });

  it('never selects the first mention’s result while the next mention is loading', async () => {
    vi.useFakeTimers();
    api.searchWorkspaceFiles.mockResolvedValueOnce({ entries: [entry('src/main.ts')] })
      .mockResolvedValueOnce({ entries: [entry('config.json')] });
    const { textarea, type, groups, press } = await mount([]);
    const draft = '检查@main 和@config';
    await type(draft, '检查@main'.length);
    await search();
    expect(groups()[0].items).toBe('main.ts');
    await act(async () => {
      textarea.setSelectionRange(draft.length, draft.length);
      textarea.dispatchEvent(new Event('keyup'));
    });
    expect(await press('Enter')).toBe(true);
    expect(selected).not.toHaveBeenCalled();
    expect(textarea.value).toBe(draft);
    expect(groups()[0]).toMatchObject({ status: 'loading', items: '' });
    await search();
    await press('Enter');
    expect(selected).toHaveBeenCalledWith(entry('config.json'));
    expect(textarea.value).toBe('检查@main 和');
  });

  it('keeps refining results visible but cannot select them before the new search completes', async () => {
    vi.useFakeTimers();
    api.searchWorkspaceFiles.mockResolvedValueOnce({ entries: [entry('map.ts')] })
      .mockResolvedValueOnce({ entries: [entry('main.ts')] });
    const { type, groups, press } = await mount([]);
    await type('看@ma');
    await search();
    await type('看@mai');
    expect(groups()[0].items).toBe('map.ts');
    expect(await press('Enter')).toBe(true);
    expect(submit).not.toHaveBeenCalled();
    expect(selected).not.toHaveBeenCalled();
    await search();
    await press('Enter');
    expect(selected).toHaveBeenCalledWith(entry('main.ts'));
  });

  it.each([
    ['project', { ...initialRoot, projectId: 'project-2' }, 'agent'],
    ['worktree', { ...initialRoot, workspacePath: 'D:/repo/.wt/b' }, 'agent'],
    ['session', initialRoot, 'another-session'],
  ] as const)('discards old results and directory navigation on a %s change', async (_, next, context) => {
    vi.useFakeTimers();
    api.searchWorkspaceFiles.mockResolvedValue({ entries: [entry('src/main.ts')] });
    api.listWorkspaceDirectory.mockImplementation(async (_, path) => path
      ? [entry('src/main.ts')] : [entry('src', 'directory')]);
    const { type, groups, press, rerender } = await mount([]);
    await type('看@main');
    await search();
    expect(groups()[0].items).toBe('main.ts');
    await rerender(next, context);
    await press('Enter');
    expect(selected).not.toHaveBeenCalled();
    expect(groups()[0]).toMatchObject({ status: 'loading', items: '' });
    await type('看@');
    await press('Enter');
    await press('Enter');
    expect(groups()[0].heading).toBe('src');
    await rerender(initialRoot);
    expect(groups()[0].items).toBe('Files');
    expect(api.listWorkspaceDirectory).toHaveBeenCalledTimes(2);
  });

  it.each(['agent', null])('keeps the menu closed after completing an adjacent mention (%s)', async context => {
    vi.useFakeTimers();
    api.searchWorkspaceFiles.mockResolvedValue({ entries: [entry('main.ts')] });
    const { host, textarea, type, press, rerender } = await mount([]);
    await rerender(initialRoot, context);
    await type('对比@a@main后文', '对比@a@main'.length);
    await search();
    await press('Enter');
    expect(textarea.value).toBe('对比@a后文');
    expect(textarea.selectionStart).toBe('对比@a'.length);
    await search();
    expect(host.querySelector('ul')!.dataset.open).toBe('false');
    expect(api.searchWorkspaceFiles).toHaveBeenCalledTimes(1);
    await press('Enter');
    expect(submit).toHaveBeenCalledOnce();
    await type('对比@a@后文', '对比@a@'.length);
    expect(host.querySelector('ul')!.dataset.open).toBe('true');
  });

  it.each([{ kind: 'limit-exceeded', max: 10 }, { kind: 'unavailable' }])(
    'preserves the query for a retry on $kind', async failure => {
      vi.useFakeTimers();
      api.searchWorkspaceFiles.mockResolvedValue({ entries: [entry('main.ts')] });
      selected.mockReturnValueOnce(failure);
      const { textarea, type, press } = await mount([]);
      await type('参考@main后文', 7);
      await search();
      expect(await press('Enter')).toBe(true);
      expect(selected).toHaveBeenCalledOnce();
      expect(textarea.value).toBe('参考@main后文');
      expect(textarea.selectionStart).toBe(7);
      await press('Enter');
      expect(textarea.value).toBe('参考后文');
    },
  );

  it('completes an already referenced file without inserting it twice', async () => {
    api.listWorkspaceDirectory.mockResolvedValue([entry('README.md')]);
    selected.mockReturnValueOnce({ kind: 'duplicate' });
    const { textarea, type, press } = await mount([]);
    await type('参考@');
    await press('Enter');
    await press('Enter');
    expect(selected).toHaveBeenCalledOnce();
    expect(textarea.value).toBe('参考');
  });

  it.each(['browse', 'dismiss'])('opens a fresh file menu after moving from another @ (%s)', async (action) => {
    const { host, textarea, type, press, groups } = await mount();
    await type('@ and @', 1);
    await press('ArrowDown');
    await press('Enter');
    expect(groups()[0]?.items).toBe('开发');
    if (action === 'dismiss') await press('Escape');
    await act(async () => {
      textarea.setSelectionRange(7, 7);
      textarea.dispatchEvent(new Event('keyup'));
    });
    expect(groups()[0]?.items).toBe('Files');
    expect(host.querySelector('ul')!.dataset.open).toBe('true');
  });

  it('searches files alone inside a sentence and leaves the caret between the original words', async () => {
    vi.useFakeTimers();
    const file = entry('docs/开发.md');
    api.searchWorkspaceFiles.mockResolvedValue({ entries: [file], truncated: false });
    const { textarea, type, press, groups } = await mount(roleGroup, '请看再解释');
    await type('请看@开再解释', 4);
    await act(async () => { vi.advanceTimersByTime(MENTION_FILE_SEARCH_DEBOUNCE_MS); });
    expect(api.searchWorkspaceFiles).toHaveBeenCalledWith(expect.anything(), '开', expect.any(String), 20);
    expect(groups()).toEqual([{ heading: 'Files', status: undefined, items: '开发.md' }]);
    await press('Enter');
    expect(selected).toHaveBeenCalledWith(file);
    expect(textarea.value).toBe('请看再解释');
    expect(textarea.selectionStart).toBe(2);
    expect(document.activeElement).toBe(textarea);
  });

  it.each([
    ['', ''],
    ['/review', '〔✦lint@src/tools〕'],
  ])('browses from a bare @ after a newline and keeps hidden text (%s)', async (prefix, skill) => {
    api.listWorkspaceDirectory.mockResolvedValue([entry('README.md')]);
    const before = ' 检查' + (skill ? '〔✦lint〕' : '') + '\n';
    const raw = prefix + ' 检查' + skill + '\n后文';
    const { host, textarea, type, press, groups } = await mount([...roleGroup, commandGroup], raw);
    await type(before + '@后文', before.length + 1);
    expect(groups()[0]?.items).toBe('Files');
    await press('Enter');
    expect(groups()[0]?.items).toBe('README.md');
    expect(textarea.selectionStart).toBe(before.length + 1);
    await press('Enter');
    expect(selected).toHaveBeenCalledWith(entry('README.md'));
    expect(host.querySelector('output')!.textContent).toBe(raw);
    expect(textarea.selectionStart).toBe(before.length);
  });
});

describe('menu trigger typed before existing text', () => {
  it('opens / at the start of existing text and keeps that text after the command', async () => {
    const { host, textarea, type, press, groups } = await mount([commandGroup], 'please check');
    await type('/please check', 1);
    expect(groups()).toEqual([{ heading: 'Agent', status: undefined, items: 'review' }]);

    await press('Enter');
    expect(host.querySelector('output')!.textContent).toBe('/review please check');
    expect(textarea.value).toBe(' please check');
  });

  it('opens @ at the start of existing text, adds a file and keeps the text', async () => {
    api.listWorkspaceDirectory.mockResolvedValue([entry('README.md')]);
    const { textarea, type, press, groups } = await mount(roleGroup, 'explain this');
    await type('@explain this', 1);
    expect(groups()[0].items).toBe('Files,Roles');

    await press('Enter');
    expect(textarea.value).toBe('@explain this');
    expect(textarea.selectionStart).toBe(1);
    expect(groups()[0].items).toBe('README.md');

    await press('Enter');
    expect(selected).toHaveBeenCalledWith(entry('README.md'));
    expect(textarea.value).toBe('explain this');
  });

  it('puts a chosen role in front of the existing text', async () => {
    const { textarea, type, press } = await mount(roleGroup, 'fix the bug');
    await type('@开fix the bug', 2);
    await press('Enter');
    expect(textarea.value).toBe('@开发 fix the bug');
  });

  it('does not open for a trigger typed after other text', async () => {
    const { type, groups } = await mount([commandGroup], 'hello');
    await type('hello /', 7);
    expect(groups()).toEqual([]);
  });
});

describe('@ mention menu rows', () => {
  async function renderMenu(groups: SlashCatalogGroup[], onSelect = vi.fn()) {
    Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
    // cmdk observes its list size and scrolls its selection into view; jsdom has neither.
    vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
    Element.prototype.scrollIntoView ??= () => {};
    const host = document.createElement('div');
    document.body.append(host);
    const root = createRoot(host);
    cleanup = async () => {
      await act(async () => root.unmount());
      host.remove();
      vi.unstubAllGlobals();
    };
    await act(async () => root.render(
      <SlashCommandMenu
        open
        variant="inline"
        groups={groups}
        activeIndex={0}
        onActiveIndexChange={() => {}}
        onDismiss={() => {}}
        onSelect={onSelect}
      >
        <textarea />
      </SlashCommandMenu>,
    ));
    return host;
  }

  it('disables retained rows for pointer selection while refreshing', async () => {
    const onSelect = vi.fn();
    const host = await renderMenu(buildMentionGroups({
      view: { kind: 'root' }, query: 'mai', roleItems: [], filesAvailable: true, labels,
      files: { status: 'loading', entries: [entry('map.ts')] },
    }), onSelect);
    const row = host.querySelector<HTMLElement>('[data-slash-item-kind="workspace-file"]')!;
    expect(row.getAttribute('aria-disabled')).toBe('true');
    expect(row.hasAttribute('data-slash-active')).toBe(false);
    await act(async () => row.click());
    expect(onSelect).not.toHaveBeenCalled();
  });

  it('marks each category with its icon and leaves other rows plain', async () => {
    const categories = buildMentionGroups({
      view: { kind: 'root' }, query: '', roleItems, filesAvailable: true, files: ready(), labels,
    });
    const host = await renderMenu([...categories, ...roleGroup]);
    const icons = [...host.querySelectorAll('[data-slash-item-kind]')].map((row) => [
      row.textContent,
      row.querySelector('svg:first-child')?.getAttribute('class')?.match(/lucide-([a-z-]+)/)?.[1] ?? null,
    ]);
    expect(icons).toEqual([
      ['Files', 'file-text'],
      ['Roles', 'brain'],
      ['开发dev', null],
    ]);
  });
});
