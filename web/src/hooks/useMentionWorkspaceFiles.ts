import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { listWorkspaceDirectory, searchWorkspaceFiles } from '@/api';
import { workspaceRootKey } from '@/lib/workspace-root';
import type { MentionFilesRequest, MentionFilesState, MentionMenuLabels } from '@/lib/slash-command';
import type { WorkspaceRootRef } from '@/types';

export const MENTION_FILE_SEARCH_LIMIT = 20;
export const MENTION_FILE_SEARCH_DEBOUNCE_MS = 150;

const IDLE: MentionFilesState = { status: 'ready', entries: [] };
const LOADING: MentionFilesState = { status: 'loading', entries: [] };

export function mentionScopeKey(root: WorkspaceRootRef | null | undefined, context?: string | null) {
  return JSON.stringify([root && workspaceRootKey(root.projectId, root.workspacePath), context]);
}

/**
 * Workspace entries for the `@` menu: one directory level while browsing, or a
 * bounded search. Only the latest request may publish; a refining search keeps
 * the previous results until its own arrive. `root` is the file root prompt
 * references resolve against; `null` (e.g. an unavailable worktree) disables it.
 */
export function useMentionWorkspaceFiles(
  root: WorkspaceRootRef | null | undefined,
  request: MentionFilesRequest | null,
  scope = mentionScopeKey(root),
): MentionFilesState {
  const projectId = root?.projectId ?? null;
  const workspacePath = root?.workspacePath ?? null;
  const kind = request?.kind;
  const value = request?.kind === 'search' ? request.query : request?.path;
  const target = useMemo(() => kind && value !== undefined && projectId
    ? { scope, kind, value, root: { projectId, workspacePath } }
    : null, [scope, kind, value, projectId, workspacePath]);
  const [result, setResult] = useState<{ target: NonNullable<typeof target>; files: MentionFilesState } | null>(null);
  const generationRef = useRef(0);

  useEffect(() => {
    const generation = ++generationRef.current;
    if (!target) {
      setResult(null);
      return;
    }
    const publish = (files: MentionFilesState) => {
      if (generationRef.current === generation) setResult({ target, files });
    };
    const load = () => {
      const pending = target.kind === 'search'
        ? searchWorkspaceFiles(target.root, target.value, `mention-${generation}`, MENTION_FILE_SEARCH_LIMIT)
          .then((result) => result.entries)
        : listWorkspaceDirectory(target.root, target.value);
      pending
        .then((entries) => publish({ status: 'ready', entries }))
        .catch(() => publish({ status: 'error', entries: [] }));
    };
    if (target.kind === 'directory') {
      load();
      return;
    }
    const timer = setTimeout(load, MENTION_FILE_SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [target]);

  // Gate the first render of a new request too, before its effect has run.
  if (!target) return IDLE;
  if (result?.target === target) return result.files;
  if (target.kind === 'search' && result?.target.kind === 'search'
    && target.scope === result.target.scope && target.value.startsWith(result.target.value)) {
    return { status: 'loading', entries: result.files.entries };
  }
  return LOADING;
}

export function useMentionMenuLabels(): MentionMenuLabels {
  const { t } = useTranslation();
  return useMemo(() => ({
    files: t('acp.mentionFiles'),
    roles: t('acp.mentionRoles'),
    workspaceRoot: t('acp.mentionWorkspaceRoot'),
  }), [t]);
}
