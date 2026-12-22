import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent as ReactKeyboardEvent, RefObject } from 'react';
import type { AcpCommandItemVm, WorkspaceDirectoryEntryVm, WorkspaceRootRef } from '@/types';
import type { AddWorkspaceFileRefResult } from '@/components/workspace/workspace-file-reference-bridge';
import { mentionScopeKey, useMentionWorkspaceFiles } from '@/hooks/useMentionWorkspaceFiles';
import { insertSkill, skillEditorValue } from '@/lib/inline-skill';
import {
  type MentionMenuLabels,
  type MentionView,
  type SlashCatalogGroup,
  type SlashCatalogItem,
  type SlashItemIdentity,
  MENTION_ROOT_VIEW,
  buildMentionGroups,
  clearSlashCommandDismissal,
  mentionFilesRequest,
  parentMentionView,
  slashCatalogGroupsHaveContent,
  commandSlashItems,
  filterSlashCatalog,
  flattenSlashCatalog,
  groupsForComposerMenuTrigger,
  leadingNativeCommand,
  matchComposerMenuQueryAt,
  matchInlineSkillQueryAt,
  replaceComposerMenuQuery,
  rememberSlashCommandDismissal,
  restoreSlashCommandDismissal,
  composerTokenText,
  unwrapSelectedSlashItem,
} from '@/lib/slash-command';

interface UseSlashCommandControllerOptions {
  input: string;
  groups?: readonly SlashCatalogGroup[];
  /** All executable slash tokens, including aliases hidden from the menu. */
  commands?: readonly AcpCommandItemVm[];
  contextKey?: string | null;
  onInputChange: (value: string) => void;
  onRole?: (item: SlashCatalogItem) => void;
  /**
   * The composer textarea. The menu query ends at its caret, and choosing an
   * item restores focus and the caret after the inserted text.
   */
  textareaRef?: RefObject<HTMLTextAreaElement | null>;
  /** Turns `@` into a categorized menu of workspace files and the catalog's roles. */
  mention?: {
    root: WorkspaceRootRef | null;
    labels: MentionMenuLabels;
    onSelectWorkspaceFile: (entry: WorkspaceDirectoryEntryVm) => AddWorkspaceFileRefResult;
  };
}

function menuScopeAt(context: string, start: number | undefined) {
  return start === undefined ? context : `${context}\0${start}`;
}

function catalogGroups(
  groups: readonly SlashCatalogGroup[] | undefined,
  commands: readonly AcpCommandItemVm[] | undefined,
): SlashCatalogGroup[] {
  if (groups) return [...groups];
  const items = commandSlashItems(commands ?? []);
  return items.length > 0 ? [{ id: 'agent', heading: 'Agent', items }] : [];
}

/** The editor hides only its committed command. A recalled history entry
 * or an uncommitted React update must not supply offsets for another draft. */
function editorOffset(text: string, textarea: HTMLTextAreaElement) {
  const prefix = textarea.dataset.valuePrefix ?? '';
  return text === prefix + textarea.value ? prefix.length : null;
}

export function useSlashCommandController({
  input,
  groups,
  commands,
  contextKey,
  onInputChange,
  onRole,
  textareaRef,
  mention,
}: UseSlashCommandControllerOptions) {
  const catalog = useMemo(() => catalogGroups(groups, commands), [commands, groups]);
  const catalogItems = useMemo(() => flattenSlashCatalog(catalog), [catalog]);
  const commandItems = useMemo(
    () => groups && commands ? commandSlashItems(commands) : catalogItems,
    [groups, commands, catalogItems],
  );
  const projection = useMemo(() => skillEditorValue(input), [input]);
  const readCaret = useCallback((): number | null => {
    const textarea = textareaRef?.current;
    if (!textarea) return input.length;
    const offset = editorOffset(projection.text, textarea);
    if (offset === null || textarea.selectionStart !== textarea.selectionEnd) return null;
    if (offset && !textarea.selectionStart) return null;
    return projection.rawOffset(offset + textarea.selectionStart);
  }, [input, projection, textareaRef]);
  const placeCaret = useCallback((textarea: HTMLTextAreaElement, raw: number) => {
    const offset = projection.text.length - textarea.value.length;
    const position = Math.max(0, projection.displayOffset(raw) - offset);
    textarea.setSelectionRange(position, position);
  }, [projection]);
  const [caret, setCaret] = useState<number | null>(input.length);
  const pendingCaretRef = useRef<number | null>(null);
  useLayoutEffect(() => {
    const textarea = textareaRef?.current;
    const pending = pendingCaretRef.current;
    const offset = textarea && pending !== null ? editorOffset(projection.text, textarea) : null;
    if (textarea && pending !== null && offset !== null) {
      pendingCaretRef.current = null;
      placeCaret(textarea, pending);
    }
    setCaret(readCaret());
  }, [placeCaret, projection, readCaret, textareaRef]);
  useEffect(() => {
    const textarea = textareaRef?.current;
    if (!textarea) return undefined;
    const sync = () => setCaret(readCaret());
    const onDocumentSelection = () => {
      if (document.activeElement === textarea) sync();
    };
    document.addEventListener('selectionchange', onDocumentSelection);
    textarea.addEventListener('keyup', sync);
    textarea.addEventListener('pointerup', sync);
    return () => {
      document.removeEventListener('selectionchange', onDocumentSelection);
      textarea.removeEventListener('keyup', sync);
      textarea.removeEventListener('pointerup', sync);
    };
  }, [readCaret, textareaRef]);
  const menuQuery = useMemo(() => {
    return matchComposerMenuQueryAt(input, caret) ?? matchInlineSkillQueryAt(input, caret);
  }, [caret, input]);

  /** Commits the next input and puts the caret (and focus) at `nextCaret`. */
  const applyInput = useCallback((next: string, nextCaret: number, editor = { value: input, onChange: onInputChange }) => {
    const textarea = textareaRef?.current;
    if (next !== editor.value || editor.value !== input) {
      pendingCaretRef.current = nextCaret;
      setCaret(nextCaret);
      editor.onChange(next);
    } else if (textarea) {
      placeCaret(textarea, nextCaret);
      setCaret(nextCaret);
    }
    textarea?.focus();
  }, [input, onInputChange, placeCaret, textareaRef]);

  const workspace = mention?.root;
  const menuContext = useMemo(() => mentionScopeKey(workspace, contextKey), [workspace, contextKey]);
  const scope = menuScopeAt(menuContext, menuQuery?.start);
  const [dismissal, setDismissal] = useState<{ scope: string; input: string } | null>(() =>
    restoreSlashCommandDismissal(menuContext, input, menuQuery?.start) ? { scope, input } : null,
  );
  const dismissed = dismissal?.scope === scope && dismissal.input === input;
  const dismissCurrent = useCallback(() => setDismissal({ scope, input }), [scope, input]);

  /** Keep the text on both sides of the active query. */
  const replaceQuery = useCallback((replacement: string) => {
    if (!menuQuery) return;
    const result = replaceComposerMenuQuery(input, menuQuery, replacement);
    if (!replacement) {
      // Restoring the caret beside another token is not a new invocation.
      const adjacent = matchComposerMenuQueryAt(result.input, result.caret);
      if (adjacent) setDismissal({ scope: menuScopeAt(menuContext, adjacent.start), input: result.input });
    }
    applyInput(result.input, result.caret);
  }, [applyInput, input, menuContext, menuQuery]);
  const [activeIndex, setActiveIndex] = useState(0);
  const [selectedIdentity, setSelectedIdentity] = useState<SlashItemIdentity | null>(null);
  const [navigation, setNavigation] = useState<{ scope: string; view: MentionView } | null>(null);
  const mentionView = navigation?.scope === scope ? navigation.view : MENTION_ROOT_VIEW;
  const setMentionView = useCallback((view: MentionView) => {
    setNavigation(view.kind === 'root' ? null : { scope, view });
  }, [scope]);
  const mentionQuery = mention && menuQuery?.trigger === '@' && !dismissed ? menuQuery.query : null;
  const mentionFiles = useMentionWorkspaceFiles(
    workspace,
    mentionQuery === null ? null : mentionFilesRequest(mentionView, mentionQuery),
    scope,
  );

  useEffect(() => {
    setActiveIndex(0);
    setNavigation(current => current?.scope === scope && menuQuery?.trigger === '@' ? current : null);
    if (!dismissed) {
      setDismissal(null);
      clearSlashCommandDismissal(menuContext);
    }
  }, [dismissed, menuContext, menuQuery, scope]);
  useEffect(() => setSelectedIdentity(null), [menuContext]);

  const mentionLabels = mention?.labels;
  const filesAvailable = Boolean(mention?.root);
  const filteredGroups = useMemo(() => {
    if (!menuQuery) return [];
    const triggerGroups = menuQuery.start === 0
      ? groupsForComposerMenuTrigger(catalog, menuQuery.trigger)
      : menuQuery.trigger === '/' ? catalog.filter(group => group.id === 'skills') : [];
    if (menuQuery.trigger === '@' && mentionLabels) {
      return buildMentionGroups({
        view: mentionView,
        query: menuQuery.query,
        roleItems: flattenSlashCatalog(triggerGroups),
        filesAvailable,
        files: mentionFiles,
        labels: mentionLabels,
      });
    }
    return filterSlashCatalog(triggerGroups, menuQuery.query);
  }, [catalog, filesAvailable, menuQuery, mentionFiles, mentionLabels, mentionView]);
  const filteredItems = useMemo(() => flattenSlashCatalog(filteredGroups), [filteredGroups]);
  const isOpen = menuQuery !== null && !dismissed && slashCatalogGroupsHaveContent(filteredGroups);
  // Asynchronous file results can shrink the list under the highlighted row.
  const activeItemIndex = activeIndex < filteredItems.length ? activeIndex : 0;

  const navigateMention = useCallback((view: MentionView) => {
    setMentionView(view);
    setActiveIndex(0);
    // A typed query searched across categories; opening a level starts browsing it.
    replaceQuery('@');
  }, [replaceQuery, setMentionView]);

  const selectCatalogItem = (item: SlashCatalogItem, body: string, editor = { value: input, onChange: onInputChange }) => {
    dismissCurrent();
    if (item.kind === 'role' && onRole) {
      onRole(item);
      textareaRef?.current?.focus();
      return;
    }
    if (item.kind === 'skill') {
      const textarea = textareaRef?.current;
      const { value } = editor;
      const view = value === input ? projection : skillEditorValue(value);
      const offset = textarea ? editorOffset(view.text, textarea) : 0;
      if (offset === null) return;
      const from = textarea ? view.rawOffset(textarea.selectionStart + offset) : value.length;
      const to = textarea ? view.rawOffset(textarea.selectionEnd + offset) : value.length;
      const next = insertSkill(value, from, to, item.name, item.skillSource);
      if (next.input === value) {
        textarea?.focus();
        const at = view.displayOffset(next.caret) - offset;
        textarea?.setSelectionRange(at, at);
        return;
      }
      applyInput(next.input, next.caret, editor);
      return;
    }
    setSelectedIdentity({ kind: item.kind, id: item.id });
    const token = composerTokenText(item);
    const next = replaceComposerMenuQuery(body, { start: 0, end: 0 }, token);
    applyInput(next.input, next.input.length);
  };

  const selectByIndex = useCallback((index: number) => {
    const item = filteredItems[index];
    if (!isOpen || !item || item.disabled) return false;
    if (item.kind === 'mention-category') {
      navigateMention(item.id === 'roles' ? { kind: 'roles' } : { kind: 'files', path: '' });
      return true;
    }
    if (item.kind === 'workspace-directory') {
      navigateMention({ kind: 'files', path: item.id });
      return true;
    }
    if (item.kind === 'workspace-file') {
      if (!item.workspaceEntry || !mention?.root) return false;
      const result = mention.onSelectWorkspaceFile(item.workspaceEntry);
      if (result.kind !== 'added' && result.kind !== 'duplicate') return true;
      setMentionView(MENTION_ROOT_VIEW);
      replaceQuery('');
      return true;
    }
    setSelectedIdentity({ kind: item.kind, id: item.id });
    if (item.kind === 'role' && onRole) {
      onRole(item);
      replaceQuery('');
    } else if (item.kind === 'skill') {
      const start = menuQuery?.start ?? 0;
      const body = input.slice(0, start) + input.slice(caret ?? input.length);
      const next = insertSkill(body, start, start, item.name, item.skillSource);
      applyInput(next.input, next.caret);
    } else {
      replaceQuery(composerTokenText(item));
    }
    dismissCurrent();
    return true;
  }, [applyInput, caret, dismissCurrent, filteredItems, input, isOpen, mention, menuQuery, navigateMention, onRole, replaceQuery, setMentionView]);

  const dismiss = useCallback(() => {
    if (menuQuery) rememberSlashCommandDismissal(menuContext, input, menuQuery.start);
    dismissCurrent();
    setMentionView(MENTION_ROOT_VIEW);
  }, [dismissCurrent, menuContext, input, menuQuery, setMentionView]);

  const committedSlashCommand = useMemo(
    () => leadingNativeCommand(input, commandItems, selectedIdentity),
    [input, commandItems, selectedIdentity],
  );
  const removeCommand = useCallback(() => {
    if (!committedSlashCommand) return;
    setSelectedIdentity(null);
    // Remove just the separator inserted with the command. Preserve indentation,
    // punctuation and the raw (source-bearing) Skill references in the suffix.
    applyInput(committedSlashCommand.suffix.replace(/^ /, ''), 0);
  }, [applyInput, committedSlashCommand]);

  const onKeyDown = useCallback((event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return false;
    if (event.key === 'Backspace' && !event.nativeEvent.isComposing) {
      const unwrappedInput = unwrapSelectedSlashItem(
        input,
        commandItems,
        event.currentTarget.selectionStart,
        event.currentTarget.selectionEnd,
        selectedIdentity,
      );
      if (unwrappedInput !== null) {
        event.preventDefault();
        applyInput(unwrappedInput, unwrappedInput.length);
        setDismissal(null);
        return true;
      }
    }
    if (!isOpen) return false;
    if (
      (event.key === 'Backspace' || event.key === 'ArrowLeft')
      && mentionView.kind !== 'root'
      && menuQuery?.trigger === '@'
      && menuQuery.query === ''
    ) {
      event.preventDefault();
      setMentionView(mentionView.kind === 'files' ? parentMentionView(mentionView) : MENTION_ROOT_VIEW);
      setActiveIndex(0);
      return true;
    }
    if (filteredItems.length === 0 && event.key !== 'Escape') {
      // A loading or empty level must not let Enter submit the bare `@`.
      if (event.key !== 'Enter' || event.shiftKey) return false;
      event.preventDefault();
      return true;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      dismiss();
      return true;
    }
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      setActiveIndex((index) => (index + 1) % filteredItems.length);
      return true;
    }
    if (event.key === 'ArrowUp') {
      event.preventDefault();
      setActiveIndex((index) => (index - 1 + filteredItems.length) % filteredItems.length);
      return true;
    }
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      // A disabled preview still owns Enter. The home composer submits on false.
      selectByIndex(activeItemIndex);
      return true;
    }
    return false;
  }, [
    activeItemIndex,
    commandItems,
    dismiss,
    filteredItems.length,
    input,
    isOpen,
    mentionView,
    setMentionView,
    menuQuery,
    applyInput,
    selectByIndex,
    selectedIdentity,
  ]);

  return {
    activeIndex: activeItemIndex,
    filteredGroups,
    filteredItems,
    filteredCommands: filteredItems,
    selectedIdentity,
    catalogItems,
    isOpen,
    onKeyDown,
    selectByIndex,
    selectCatalogItem,
    committedSlashCommand,
    removeCommand,
    dismiss,
    setActiveIndex,
  };
}
