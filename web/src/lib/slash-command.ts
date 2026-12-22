import type { AcpCommandItemVm, WorkspaceDirectoryEntryVm } from '@/types';
import { BoundedLruCache } from './bounded-lru-cache';

const SLASH_QUERY_RE = /^\/([\p{L}\p{N}._:-]*)$/u;
const MENTION_QUERY_RE = /@([\p{L}\p{N}._:-]*)$/u;
const LEADING_COMPOSER_TOKEN_RE = /^([/@])([\p{L}\p{N}._:-]+)/u;
const SLASH_COMMAND_SEPARATOR_RE = /^[\s\p{P}]/u;
const MAX_VISIBLE_SLASH_COMMANDS = 512;
// Escape survives remounts, but must not retain drafts for every session ever opened.
const MAX_DISMISSED_QUERIES = 16;
const dismissedSlashQueries = new BoundedLruCache<string, { input: string; start: number }>(MAX_DISMISSED_QUERIES);

export interface CommittedSlashCommand {
  command: AcpCommandItemVm;
  prefix: string;
  suffix: string;
}

export type SlashCatalogItemKind =
  | 'role'
  | 'command'
  | 'skill'
  | 'mention-category'
  | 'workspace-directory'
  | 'workspace-file';

export interface SlashCatalogItem {
  kind: SlashCatalogItemKind;
  disabled?: boolean;
  skillSource?: string;
  id: string;
  name: string;
  description: string;
  inputHint?: string;
  content?: string;
  profileName?: string;
  /** Workspace entry behind a `workspace-directory` / `workspace-file` item. */
  workspaceEntry?: WorkspaceDirectoryEntryVm;
}

export type SlashCatalogGroupStatus = 'loading' | 'empty' | 'error';

export interface SlashCatalogGroup {
  id: 'roles' | 'agent' | 'skills' | 'mention-categories' | 'workspace-files';
  heading: string;
  items: SlashCatalogItem[];
  /** Shown in place of items while a group's entries are loading, empty or failed. */
  status?: SlashCatalogGroupStatus;
}

export type MentionCategory = 'files' | 'roles';

/** Where the `@` menu is: the category list, the role list, or a workspace directory. */
export type MentionView =
  | { kind: 'root' }
  | { kind: 'roles' }
  | { kind: 'files'; path: string };

export const MENTION_ROOT_VIEW: MentionView = { kind: 'root' };

/** Workspace entries the `@` menu needs for its current view. */
export type MentionFilesRequest =
  | { kind: 'directory'; path: string }
  | { kind: 'search'; query: string };

export interface MentionFilesState {
  status: 'loading' | 'ready' | 'error';
  entries: readonly WorkspaceDirectoryEntryVm[];
}

export interface MentionMenuLabels {
  files: string;
  roles: string;
  workspaceRoot: string;
}

export function mentionFilesRequest(view: MentionView, query: string): MentionFilesRequest | null {
  const keyword = query.trim();
  if (view.kind === 'roles') return null;
  if (keyword) return { kind: 'search', query: keyword };
  return view.kind === 'files' ? { kind: 'directory', path: view.path } : null;
}

export function parentMentionView(view: MentionView): MentionView {
  if (view.kind !== 'files' || !view.path) return MENTION_ROOT_VIEW;
  const separator = view.path.lastIndexOf('/');
  return { kind: 'files', path: separator < 0 ? '' : view.path.slice(0, separator) };
}

function workspaceEntryItem(entry: WorkspaceDirectoryEntryVm): SlashCatalogItem | null {
  const path = entry.relativePath.replaceAll('\\', '/');
  if (entry.kind === 'directory') {
    return { kind: 'workspace-directory', id: path, name: entry.name, description: '', workspaceEntry: entry };
  }
  if (entry.kind !== 'file') return null;
  const separator = path.lastIndexOf('/');
  return {
    kind: 'workspace-file',
    id: path,
    name: entry.name,
    description: separator < 0 ? '' : path.slice(0, separator),
    workspaceEntry: entry,
  };
}

function workspaceFilesGroup(heading: string, files: MentionFilesState): SlashCatalogGroup {
  const items = files.entries.flatMap((entry) => workspaceEntryItem(entry) ?? []);
  // Retained rows are a preview only, never candidates for the new query.
  if (files.status === 'loading') {
    for (const item of items) item.disabled = true;
  }
  const status = files.status !== 'ready' ? files.status : items.length ? undefined : 'empty';
  return { id: 'workspace-files', heading, items, ...(status ? { status } : {}) };
}

/**
 * Groups of the `@` menu. With no query it navigates: categories, then roles or
 * workspace directories. A query searches every available category at once.
 */
export function buildMentionGroups({
  view,
  query,
  roleItems,
  filesAvailable,
  files,
  labels,
}: {
  view: MentionView;
  query: string;
  roleItems: readonly SlashCatalogItem[];
  filesAvailable: boolean;
  files: MentionFilesState;
  labels: MentionMenuLabels;
}): SlashCatalogGroup[] {
  const keyword = query.trim();
  const roles = (items: readonly SlashCatalogItem[], heading: string): SlashCatalogGroup[] => (
    items.length > 0 ? [{ id: 'roles', heading, items: [...items] }] : []
  );
  if (view.kind === 'roles') {
    return filterSlashCatalog(roles(roleItems, ''), keyword);
  }
  if (view.kind === 'files') {
    if (!filesAvailable) return [];
    return [workspaceFilesGroup(keyword ? labels.files : view.path || labels.workspaceRoot, files)];
  }
  if (keyword) {
    return [
      ...filterSlashCatalog(roles(roleItems, labels.roles), keyword),
      ...(filesAvailable ? [workspaceFilesGroup(labels.files, files)] : []),
    ];
  }
  const categories: SlashCatalogItem[] = [
    ...(filesAvailable ? [{ kind: 'mention-category' as const, id: 'files', name: labels.files, description: '' }] : []),
    ...(roleItems.length > 0 ? [{ kind: 'mention-category' as const, id: 'roles', name: labels.roles, description: '' }] : []),
  ];
  return categories.length > 0 ? [{ id: 'mention-categories', heading: '', items: categories }] : [];
}

export function slashCatalogGroupsHaveContent(groups: readonly SlashCatalogGroup[]): boolean {
  return groups.some((group) => group.items.length > 0 || group.status !== undefined);
}

export interface SlashItemIdentity {
  kind: SlashCatalogItemKind;
  id: string;
}

export interface CommittedSlashItem {
  item: SlashCatalogItem;
  prefix: string;
  suffix: string;
}

export function slashCatalogItemValue(item: SlashCatalogItem): string {
  return `${item.kind}:${item.id}`;
}

export function slashTokenFromName(name: string): string {
  return name
    .trim()
    .replace(/^[@/]+/u, '')
    .replace(/[/\s]+/gu, '-')
    .replace(/[^\p{L}\p{N}._:-]+/gu, '-')
    .replace(/-+/gu, '-')
    .replace(/^-+|-+$/gu, '');
}

export function slashTagDisplayName(prefix: string): string {
  return prefix.replace(/^[@/]+/u, '');
}

export function roleSlashItems(
  profiles: readonly { id: string; name: string; summary: string; content: string }[],
): SlashCatalogItem[] {
  return profiles.flatMap((profile) => {
    const name = slashTokenFromName(profile.name);
    if (!name) return [];
    return [{
      kind: 'role' as const,
      id: profile.id,
      name,
      description: profile.summary,
      content: profile.content,
      profileName: profile.name,
    }];
  });
}

export function commandSlashItems(commands: readonly AcpCommandItemVm[]): SlashCatalogItem[] {
  return commands.map((command) => ({
    kind: 'command' as const,
    id: command.name,
    name: command.name,
    description: command.description,
    ...(command.inputHint ? { inputHint: command.inputHint } : {}),
  }));
}

export function buildSlashCatalog(
  agentHeading: string,
  profiles: readonly { id: string; name: string; summary: string; content: string }[],
  commands: readonly AcpCommandItemVm[],
  skills: readonly AcpCommandItemVm[] = [],
  skillHeading = '',
): SlashCatalogGroup[] {
  const groups: SlashCatalogGroup[] = [];
  const roles = roleSlashItems(profiles);
  if (roles.length > 0) {
    groups.push({ id: 'roles', heading: '', items: roles });
  }
  if (commands.length) {
    groups.push({ id: 'agent', heading: agentHeading, items: commandSlashItems(commands) });
  }
  if (skills.length) {
    groups.push({
      id: 'skills',
      heading: skillHeading,
      items: skills.map(({ name, description, skillSource }) => ({
        kind: 'skill', id: skillSource ? `${name}@${skillSource}` : name,
        name, description, skillSource,
      })),
    });
  }
  return groups;
}

export function flattenSlashCatalog(groups: readonly SlashCatalogGroup[]): SlashCatalogItem[] {
  return groups.flatMap((group) => group.items);
}

export function composerShortcutKey(groups: readonly SlashCatalogGroup[]) {
  const roles = groups.some(group => group.id === 'roles' && group.items.length);
  const skills = groups.some(group => group.id === 'skills' && group.items.length);
  if (skills) return roles ? 'acp.shortcutsWithRole' : 'acp.shortcuts';
  return roles ? 'acp.mentionFilesAndRoles' : 'acp.mentionFilesOnly';
}

export function filterSlashCatalog(
  groups: readonly SlashCatalogGroup[],
  query: string,
): SlashCatalogGroup[] {
  const keyword = query.trim().toLocaleLowerCase();
  return groups.flatMap((group) => {
    const items = keyword
      ? group.items.filter((item) => item.name.toLocaleLowerCase().includes(keyword))
      : group.items;
    return items.length > 0 ? [{ ...group, items: [...items] }] : [];
  });
}

export function parseCommittedSlashItem(
  input: string,
  items: readonly SlashCatalogItem[],
  selectedIdentity: SlashItemIdentity | null = null,
): CommittedSlashItem | null {
  const match = input.match(LEADING_COMPOSER_TOKEN_RE);
  if (!match) return null;
  const trigger = match[1];
  const typedName = match[2];
  const prefixLength = typedName.length + 1;
  const suffix = input.slice(prefixLength);
  if (!suffix || !SLASH_COMMAND_SEPARATOR_RE.test(suffix)) return null;
  const expectedKind: SlashCatalogItemKind = trigger === '@' ? 'role' : 'command';
  const matches = items.filter(
    (candidate) => candidate.kind === expectedKind
      && candidate.name.localeCompare(typedName, undefined, { sensitivity: 'accent' }) === 0,
  );
  if (matches.length === 0) return null;
  const selected = selectedIdentity
    ? matches.find((item) => item.kind === selectedIdentity.kind && item.id === selectedIdentity.id)
    : undefined;
  return {
    item: selected ?? matches[0],
    prefix: input.slice(0, prefixLength),
    suffix,
  };
}

export function unwrapSelectedSlashItem(
  input: string,
  items: readonly SlashCatalogItem[],
  selectionStart: number | null,
  selectionEnd: number | null,
  selectedIdentity: SlashItemIdentity | null = null,
): string | null {
  if (selectionStart === null || selectionEnd === null || selectionStart !== selectionEnd) {
    return null;
  }
  const committed = parseCommittedSlashItem(input, items, selectedIdentity);
  if (!committed || committed.suffix !== ' ') return null;
  return committed.prefix;
}

export function committedRoleSnapshot(committed: CommittedSlashItem | null): {
  profileId: string;
  name: string;
  content: string;
} | null {
  return committed ? catalogRoleSnapshot(committed.item) : null;
}

export function catalogRoleSnapshot(item: SlashCatalogItem) {
  if (item.kind !== 'role' || !item.content?.trim()) return null;
  return {
    profileId: item.id,
    name: item.profileName ?? item.name,
    content: item.content,
  };
}

export function slashSendableText(input: string, committed: CommittedSlashItem | null): string {
  return committed?.item.kind === 'role' ? committed.suffix : input;
}

export function leadingNativeCommand(input: string, items: readonly SlashCatalogItem[], selected: SlashItemIdentity | null) {
  const match = parseCommittedSlashItem(input, items, selected);
  return match?.item.kind === 'command' ? match : null;
}

export function composerTokenText(item: Pick<SlashCatalogItem, 'kind' | 'name'>): string {
  return item.kind === 'role' ? `@${item.name} ` : slashCommandText(item.name);
}

export function composerTextFromPromptRole(
  role: { name: string } | null | undefined,
  displayText = '',
): string {
  const name = role?.name.trim();
  if (!name) return displayText;
  return `${composerTokenText({ kind: 'role', name: slashTokenFromName(name) })}${displayText}`;
}

export type ComposerMenuTrigger = '/' | '@';

interface ComposerMenuQuery {
  trigger: ComposerMenuTrigger;
  query: string;
  start: number;
  end: number;
}

export function matchComposerMenuQuery(input: string): ComposerMenuQuery | null {
  return matchComposerMenuQueryAt(input, input.length);
}

/** Only commands are anchored to the start. Both triggers stop at the caret. */
export function matchComposerMenuQueryAt(
  input: string,
  caret: number | null,
): ComposerMenuQuery | null {
  if (caret === null) return null;
  const head = input.slice(0, caret);
  const mention = MENTION_QUERY_RE.exec(head);
  if (mention) return { trigger: '@', query: mention[1], start: mention.index, end: head.length };
  const slash = SLASH_QUERY_RE.exec(head);
  if (slash) return { trigger: '/', query: slash[1], start: 0, end: head.length };
  return null;
}

// Inline / is a Skill picker only. Never activate within paths, URLs or an existing reference.
export function matchInlineSkillQueryAt(input: string, caret: number | null) {
  if (caret === null) return null;
  const start = input.lastIndexOf('/', caret - 1);
  if (start <= 0 || !/[\s〕\p{Script=Han}，。！？、]/u.test(input[start - 1])) return null;
  const match = input.slice(start, caret).match(SLASH_QUERY_RE);
  return match ? { trigger: '/' as const, query: match[1], start, end: caret } : null;
}

/** Replace exactly the matched range, or insert at an empty range. */
export function replaceComposerMenuQuery(
  input: string,
  { start, end }: Pick<ComposerMenuQuery, 'start' | 'end'>,
  replacement: string,
): { input: string; caret: number } {
  const rest = input.slice(end);
  // A completed token needs one separator before the text that follows it.
  const text = replacement.endsWith(' ') && /^\s/u.test(rest) ? replacement.trimEnd() : replacement;
  return { input: input.slice(0, start) + text + rest, caret: start + text.length };
}

export function matchSlashCommandQuery(input: string): string | null {
  const match = matchComposerMenuQuery(input);
  return match?.trigger === '/' ? match.query : null;
}

export function groupsForComposerMenuTrigger(
  groups: readonly SlashCatalogGroup[],
  trigger: ComposerMenuTrigger,
): SlashCatalogGroup[] {
  return groups.filter((group) => (trigger === '@' ? group.id === 'roles' : group.id === 'agent' || group.id === 'skills'));
}

export function filterSlashCommands(
  commands: readonly AcpCommandItemVm[],
  query: string,
): AcpCommandItemVm[] {
  const keyword = query.trim().toLocaleLowerCase();
  if (!keyword) return [...commands];
  return commands.filter((command) =>
    command.name.toLocaleLowerCase().includes(keyword),
  );
}

export function mergeSlashCommandSources(
  preferred: readonly unknown[] | null | undefined,
  fallback: readonly unknown[],
): AcpCommandItemVm[] {
  const merged: AcpCommandItemVm[] = [];
  const names = new Set<string>();
  for (const candidate of [...(preferred ?? []), ...fallback]) {
    const command = normalizeSlashCommand(candidate);
    if (!command) continue;
    const { name } = command;
    const normalizedName = (command.reportedSkill ?? 'command') + ':' + name.toLocaleLowerCase();
    if (!name || names.has(normalizedName)) continue;
    names.add(normalizedName);
    merged.push(command);
    if (merged.length >= MAX_VISIBLE_SLASH_COMMANDS) break;
  }
  return merged;
}

function normalizeSlashCommand(candidate: unknown): AcpCommandItemVm | null {
  if (!candidate || typeof candidate !== 'object') return null;
  const value = candidate as Record<string, unknown>;
  if (typeof value.name !== 'string' || value.skillSource) return null;
  const meta = value._meta as Record<string, unknown> | null | undefined;
  let name = value.name.trim().replace(/^\/+/, '');
  let reportedSkill = value.reportedSkill as AcpCommandItemVm['reportedSkill'];
  // Live session updates contain raw ACP rows. Doctor catalogs already use reportedSkill.
  if (name.startsWith('$')) {
    name = name.slice(1);
    reportedSkill = 'dollar';
  } else if (name.startsWith('skill:')) {
    name = name.slice('skill:'.length);
    reportedSkill = 'namespaced';
  } else if (meta?.type === 'skill' || meta?.isSkill === true || meta?.commandType === 'Skill') {
    reportedSkill = meta.source === 'user' || meta.source === 'project' ? meta.source : 'slash';
  }
  return {
    name,
    ...(reportedSkill ? { reportedSkill } : {}),
    description: typeof value.description === 'string' ? value.description : '',
    ...(typeof value.inputHint === 'string' ? { inputHint: value.inputHint } : {}),
  };
}

export function agentComposerCatalog(
  agent: string | null | undefined,
  rows: readonly unknown[],
  documents: readonly AcpCommandItemVm[],
) {
  const commands = new Map<string, AcpCommandItemVm>();
  // Menu deduplication must not revoke an already selected ACP command.
  const aliases: AcpCommandItemVm[] = [];
  const reported = new Map<string, Set<AcpCommandItemVm['reportedSkill']>>();
  const local = new Set(documents.map(item => item.name));
  // Claude ACP lists Skill invocations as untyped slash entries. Match the
  // scoped description too, as in turn_skill.rs, so real namesakes survive.
  const claudeAliases = new Set<string>();
  if (agent === 'claude-acp') {
    for (const doc of documents) {
      if (!doc.skillSource || !doc.description.trim()) continue;
      const scope = doc.skillSource.startsWith('~/') ? 'user' : 'project';
      claudeAliases.add(`${doc.name}\0${doc.description.trim()} (${scope})`);
    }
  }
  for (const row of mergeSlashCommandSources(rows, [])) {
    if (!row.reportedSkill) {
      const alias = (agent === 'claude-acp' && claudeAliases.has(`${row.name}\0${row.description.trim()}`))
        || (agent === 'cursor' && local.has(row.name) && /\((?:project |user |builtin )?skill\)$/u.test(row.description));
      if (alias) aliases.push(row);
      else commands.set(row.name, row);
      continue;
    }
    let kinds = reported.get(row.name);
    if (!kinds) reported.set(row.name, kinds = new Set());
    kinds.add(row.reportedSkill);
    // Keep standalone Agent slash actions usable even without an installed document.
    if (row.reportedSkill === 'dollar') continue;
    const action = row.reportedSkill === 'namespaced' ? { ...row, name: 'skill:' + row.name } : row;
    if (local.has(row.name)) aliases.push(action);
    else if (!commands.has(action.name)) commands.set(action.name, action);
  }
  const skills = documents.filter(item => {
    const kinds = reported.get(item.name);
    if (agent !== 'codebuddy-code' || !kinds || !item.skillSource) return true;
    if (!kinds.has('user') && !kinds.has('project')) return true;
    return kinds.has(item.skillSource.startsWith('~/') ? 'user' : 'project');
  });
  const visible = [...commands.values()];
  // A real command owns its spelling when a Skill alias uses the same token.
  for (const alias of aliases) {
    if (!commands.has(alias.name)) commands.set(alias.name, alias);
  }
  const executableCommands = commands.size === visible.length ? visible : [...commands.values()];
  return { commands: visible, skills, executableCommands };
}

export function slashCommandText(commandName: string): string {
  return `/${commandName.trim().replace(/^[@/]+/, '')} `;
}

export function unwrapSelectedSlashCommand(
  input: string,
  commands: readonly AcpCommandItemVm[],
  selectionStart: number | null,
  selectionEnd: number | null,
): string | null {
  return unwrapSelectedSlashItem(
    input,
    commandSlashItems(commands),
    selectionStart,
    selectionEnd,
  );
}

/**
 * CC 内建的「会话内改配置」local 命令：由 CLI 本地执行、不经模型。其中 /model
 * 会重建 agent 侧工具集，导致 ACP session/new 注入的 MCP 服务器（如
 * gold-band-connections）从可用工具中消失（现场事故）。这类命令不能转发原始
 * 文本，须由产品路由到等价的原生设置（session/set_config_option）。
 */
const SESSION_MUTATING_LOCAL_SLASH_COMMANDS: ReadonlySet<string> = new Set(['model']);

export function isSessionMutatingLocalSlashCommand(name: string): boolean {
  return SESSION_MUTATING_LOCAL_SLASH_COMMANDS.has(name.toLowerCase());
}

/**
 * /model 是 CC 内建 local 命令（固定知识），识别不得依赖动态 agent 命令目录：
 * 目录加载失败或未收录时，`/model sonnet` 会原样转发给 agent 触发工具集重建
 * （现场事故 d596d1c9）。这里直接对原始输入做固定模式匹配。
 * @returns 命令参数（`/model` 后的剩余文本，已 trim）；非 /model 输入返回 null。
 */
export function parseModelSlashInput(input: string): string | null {
  const match = input.trimStart().match(/^\/model(?:\s+(.*))?$/i);
  if (!match) return null;
  return (match[1] ?? '').trim();
}

/**
 * 连接工具失联标记（连接→对话工具契约，见 src/prompts 下 connections/tool-usage.md）：
 * agent 在可用工具里找不到 gold-band-connections 工具时以该标记结束本轮。前端
 * 据此显示失联提示。下一轮由后端尝试重注册，客户端不重发用户消息。
 */
export const CONNECTION_TOOLS_MISSING_MARKER = '[gold-band:connection-tools-missing]';

export function parseCommittedSlashCommand(
  input: string,
  commands: readonly AcpCommandItemVm[],
): CommittedSlashCommand | null {
  const committed = parseCommittedSlashItem(input, commandSlashItems(commands));
  if (!committed) return null;
  return {
    command: {
      name: committed.item.name,
      description: committed.item.description,
      ...(committed.item.inputHint ? { inputHint: committed.item.inputHint } : {}),
    },
    prefix: committed.prefix,
    suffix: committed.suffix,
  };
}

export function rememberSlashCommandDismissal(
  contextKey: string | null | undefined,
  input: string,
  start: number,
): void {
  if (contextKey) dismissedSlashQueries.set(contextKey, { input, start });
}

export function restoreSlashCommandDismissal(
  contextKey: string | null | undefined,
  input: string,
  start: number | undefined,
): boolean {
  if (!contextKey) return false;
  const dismissed = dismissedSlashQueries.get(contextKey);
  if (dismissed?.input !== input || dismissed.start !== start) {
    dismissedSlashQueries.delete(contextKey);
    return false;
  }
  return true;
}

export function clearSlashCommandDismissal(
  contextKey: string | null | undefined,
): void {
  if (contextKey) dismissedSlashQueries.delete(contextKey);
}

export interface ActiveSlashCommandScrollInput {
  containerScrollTop: number;
  containerHeight: number;
  itemOffsetTop: number;
  itemOffsetHeight: number;
}

export function getScrollTopForActiveSlashCommand({
  containerScrollTop,
  containerHeight,
  itemOffsetTop,
  itemOffsetHeight,
}: ActiveSlashCommandScrollInput): number {
  const viewportBottom = containerScrollTop + containerHeight;
  const itemBottom = itemOffsetTop + itemOffsetHeight;
  if (itemOffsetTop < containerScrollTop) return itemOffsetTop;
  if (itemBottom > viewportBottom) return itemBottom - containerHeight;
  return containerScrollTop;
}
