import { useCallback, useMemo, useRef, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { openWorkspacePathInFileManager, resolveWorkspaceFileLink } from '@/api';
import {
  MarkdownResourceLinkProvider,
  type MarkdownLocalFileResolution,
  type MarkdownLocalFileTarget,
  type MarkdownResourceLinkError,
  type MarkdownResourceLinkOpenResult,
} from '@/components/prompt-kit/markdown';
import { useWorkspaceFileReferenceCommands, useWorkspaceFileReferencePresentation } from '../workspace-file-reference-bridge';
import type { ResolvedWorkspaceFileLinkVm, WorkspaceRootRef } from '@/types';
import {
  fileBrowserWorkspaceResourceKey,
  fileWorkspaceResourceKey,
  useRightWorkspaceCommands,
} from '../right-workspace-context';
import { fileContentStore } from './file-content-store';
import { classifyWebTarget } from '../browser/web-target';
import { openWebTarget } from '../browser/open-web-target';
import type { BrowserPreferences } from '@/types';

function fileName(path: string) {
  const raw = path.replaceAll('\\', '/').split('/').at(-1) || path;
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function fileLinkError(reason: unknown): MarkdownResourceLinkError {
  if (typeof reason !== 'object' || !reason) {
    return { code: 'workspace-file.path-invalid', params: {} };
  }
  const value = reason as { code?: unknown; params?: unknown };
  return {
    code: typeof value.code === 'string' ? value.code : 'workspace-file.path-invalid',
    params: typeof value.params === 'object' && value.params
      ? value.params as Record<string, unknown>
      : {},
  };
}

export function WorkspaceFileLinkProvider({ children, browserPreferences }: { children: ReactNode; browserPreferences: BrowserPreferences }) {
  const { t } = useTranslation();
  const workspace = useRightWorkspaceCommands();
  const targetRevisionsRef = useRef(new Map<string, number>());
  const openWebUrl = useCallback(async (href: string) => {
    await openWebTarget(href, {
      root: workspace.currentFileRoot(),
      scopeKey: workspace.scopeKey,
      openResource: workspace.openResource,
      browserTitle: t('workspace.browser.title'),
      browserPreferences,
    });
  }, [browserPreferences, t, workspace.currentFileRoot, workspace.openResource, workspace.scopeKey]);
  const linkRoot = useCallback((): WorkspaceRootRef | MarkdownResourceLinkError => {
    if (!workspace.projectId || !workspace.scopeKey) {
      return { code: 'workspace-file.project-not-found', params: {} };
    }
    // Links resolve against the current file root; an unavailable worktree
    // never falls back to the project root.
    const root = workspace.currentFileRoot();
    return root ?? { code: 'workspace-file.workspace-unavailable', params: {} };
  }, [workspace.currentFileRoot, workspace.projectId, workspace.scopeKey]);
  /** Opens an already resolved link in the file tab, adopting or priming its external grant. */
  const openResolvedLink = useCallback(async (resolved: ResolvedWorkspaceFileLinkVm, root: WorkspaceRootRef): Promise<MarkdownResourceLinkOpenResult> => {
    const key = fileWorkspaceResourceKey(workspace.projectId!, resolved.locator.canonicalPath);
    const fileBrowser = workspace.getResource(fileBrowserWorkspaceResourceKey(workspace.projectId!));
    const existing = fileBrowser?.kind === 'file-browser'
      && fileBrowser.selectedFile?.key === key
      ? fileBrowser.selectedFile
      : null;
    const grantAdopted = Boolean(
      resolved.externalAccessGrant
      && await fileContentStore.reauthorize(key, resolved.externalAccessGrant),
    );
    if (!grantAdopted) {
      fileContentStore.primeExternalGrant(
        key,
        workspace.projectId!,
        resolved.locator.canonicalPath,
        resolved.externalAccessGrant,
      );
    }
    const targetRevision = Math.max(
      existing?.targetRevision ?? 0,
      targetRevisionsRef.current.get(key) ?? 0,
    ) + 1;
    targetRevisionsRef.current.set(key, targetRevision);
    await workspace.openResource({
      kind: 'file',
      key,
      scopeKey: workspace.scopeKey!,
      projectId: workspace.projectId!,
      workspacePath: root.workspacePath,
      title: fileName(resolved.locator.canonicalPath),
      description: resolved.locator.relativePath ?? resolved.locator.canonicalPath,
      attention: false,
      locator: resolved.locator,
      target: resolved.target,
      targetRevision,
    });
    return { status: 'opened' };
  }, [workspace.getResource, workspace.openResource, workspace.projectId, workspace.scopeKey]);
  const openLocalFile = useCallback(async (
    rawHref: string,
    baseCanonicalPath?: string | null,
  ): Promise<MarkdownResourceLinkOpenResult> => {
    const root = linkRoot();
    if ('code' in root) return { status: 'error', error: root };
    if (classifyWebTarget(rawHref) === 'local-html') {
      const result = await openWebTarget(rawHref, {
        root, baseCanonicalPath,
        scopeKey: workspace.scopeKey,
        openResource: workspace.openResource,
        browserTitle: t('workspace.browser.title'),
      });
      return result.status === 'opened'
        ? { status: 'opened' }
        : { status: 'error', error: result.error };
    }
    try {
      const resolved = await resolveWorkspaceFileLink(root, rawHref, baseCanonicalPath);
      return await openResolvedLink(resolved, root);
    } catch (reason) {
      return { status: 'error', error: fileLinkError(reason) };
    }
  }, [linkRoot, openResolvedLink, t, workspace.openResource, workspace.scopeKey]);
  /** Resolves a link for its context menu (external apps, file manager, copy, reference) without opening it. */
  const resolveLocalFile = useCallback(async (rawHref: string, baseCanonicalPath?: string | null): Promise<MarkdownLocalFileResolution> => {
    const root = linkRoot();
    if ('code' in root) return { status: 'error', error: root };
    try {
      const resolved = await resolveWorkspaceFileLink(root, rawHref, baseCanonicalPath);
      const key = fileWorkspaceResourceKey(workspace.projectId!, resolved.locator.canonicalPath);
      fileContentStore.primeExternalGrant(key, workspace.projectId!, resolved.locator.canonicalPath, resolved.externalAccessGrant);
      return {
        status: 'resolved',
        target: {
          projectId: workspace.projectId!,
          workspacePath: root.workspacePath,
          canonicalPath: resolved.locator.canonicalPath,
          relativePath: resolved.locator.relativePath,
          externalAccessToken: fileContentStore.externalAccessToken(key),
          line: resolved.target?.line ?? null,
          column: resolved.target?.column ?? null,
        },
      };
    } catch (reason) {
      return { status: 'error', error: fileLinkError(reason) };
    }
  }, [linkRoot, workspace.projectId]);
  const revealLocalFile = useCallback(async (target: MarkdownLocalFileTarget) => {
    if (!target.relativePath) {
      throw { code: 'workspace-file.path-outside-workspace', params: {} };
    }
    await openWorkspacePathInFileManager({ projectId: target.projectId, workspacePath: target.workspacePath }, target.relativePath);
  }, []);
  const composer = useWorkspaceFileReferenceCommands();
  const { isDocked } = useWorkspaceFileReferencePresentation();
  const referenceLocalFile = useCallback(async (target: MarkdownLocalFileTarget) => {
    const addReference = composer?.captureFileReferenceTarget();
    if (!addReference || !target.relativePath) {
      throw { code: 'workspace-file.unsupported', params: {} };
    }
    addReference({
      id: `workspace:${target.projectId}:${target.relativePath}`,
      source: { kind: 'workspace', projectId: target.projectId, relativePath: target.relativePath },
      projectId: target.projectId,
      relativePath: target.relativePath,
      name: fileName(target.canonicalPath),
      byteLength: null,
      mimeType: 'application/octet-stream',
      canonicalPath: target.canonicalPath,
    }, { isDocked });
  }, [composer, isDocked]);
  const handler = useMemo(
    () => workspace.projectId && workspace.scopeKey
      ? { openLocalFile, openWebUrl, resolveLocalFile, revealLocalFile, referenceLocalFile }
      : null,
    [openLocalFile, openWebUrl, referenceLocalFile, resolveLocalFile, revealLocalFile, workspace.projectId, workspace.scopeKey],
  );
  return <MarkdownResourceLinkProvider handler={handler}>{children}</MarkdownResourceLinkProvider>;
}
