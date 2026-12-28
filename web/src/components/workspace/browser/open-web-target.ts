import { browserResolveLocalHtml, openExternalUrl } from '@/api';
import type { BrowserResolveLocalHtmlInput } from '@/api/client';
import type { RightWorkspaceCommands } from '../right-workspace-context';
import type { BrowserPreferences, WorkspaceRootRef } from '@/types';
import { focusWorkspaceWindow, workspaceWindowOwner, workspaceWindowOwns, isWorkspaceWindowShell } from '@/lib/workspace-detached';
import { browserResource, OPEN_BROWSER_PAGE_EVENT } from './browser-surface';
import { browserSessionStore } from './browser-session-store';
import {
  classifyWebTarget,
  isLocalhostUrl,
  normalizeBrowserAddress,
} from './web-target';

export interface OpenWebTargetContext {
  /** File root local documents resolve against; `null` when none is available. */
  root: WorkspaceRootRef | null;
  /** Source document of a relative local href (absent for workspace-root links). */
  baseCanonicalPath?: string | null;
  scopeKey: string | null;
  openResource: RightWorkspaceCommands['openResource'];
  browserTitle: string;
  resolveLocalHtml?: typeof browserResolveLocalHtml;
  openSystemUrl?: typeof openExternalUrl;
  browserPreferences?: BrowserPreferences;
}

export type OpenWebTargetResult =
  | { status: 'opened'; kind: 'browser' | 'file' | 'system'; pageId?: string }
  | { status: 'error'; error: { code: string; params: Record<string, unknown> } };

export async function openWebTarget(
  href: string,
  context: OpenWebTargetContext,
): Promise<OpenWebTargetResult> {
  const kind = classifyWebTarget(href);
  if (kind === 'invalid') {
    return { status: 'error', error: { code: 'browser.navigation.invalid', params: {} } };
  }
  if (kind === 'system') {
    await (context.openSystemUrl ?? openExternalUrl)(href);
    return { status: 'opened', kind: 'system' };
  }
  if (kind === 'http' && context.browserPreferences) {
    const openInBrowser = isLocalhostUrl(href)
      ? context.browserPreferences.openLocalLinksInBrowser
      : context.browserPreferences.openWebLinksInBrowser;
    if (!openInBrowser) {
      await (context.openSystemUrl ?? openExternalUrl)(normalizeBrowserAddress(href, context.browserPreferences.searchEngine));
      return { status: 'opened', kind: 'system' };
    }
  }
  if (kind === 'local-file') {
    return { status: 'error', error: { code: 'browser.navigation.invalid', params: {} } };
  }
  if (kind === 'local-html') {
    return openResolvedLocalDocument({ kind: 'href', href }, context);
  }
  return openBrowserPage(normalizeBrowserAddress(href, context.browserPreferences?.searchEngine), context.scopeKey, context);
}

/** Opens a literal canonical HTML/SVG path, not a URL or percent-encoded href. */
export async function openLocalDocumentInBrowser(
  path: string,
  context: OpenWebTargetContext,
): Promise<OpenWebTargetResult> {
  return openResolvedLocalDocument({ kind: 'path', path }, context);
}

async function openResolvedLocalDocument(
  target: BrowserResolveLocalHtmlInput['target'],
  context: OpenWebTargetContext,
): Promise<OpenWebTargetResult> {
  if (!context.scopeKey) {
    return { status: 'error', error: { code: 'workspace-file.project-not-found', params: {} } };
  }
  if (!context.root) {
    return { status: 'error', error: { code: 'workspace-file.workspace-unavailable', params: {} } };
  }
  let url: string;
  try {
    const resolved = await (context.resolveLocalHtml ?? browserResolveLocalHtml)({
      ...context.root,
      ...(target.kind === 'href' && context.baseCanonicalPath ? { baseCanonicalPath: context.baseCanonicalPath } : {}),
      target,
    });
    url = resolved.url;
  } catch (reason) {
    const value = reason as { code?: unknown; params?: unknown };
    return {
      status: 'error',
      error: {
        code: typeof value.code === 'string' ? value.code : 'browser.local_html.grant_failed',
        params: typeof value.params === 'object' && value.params
          ? value.params as Record<string, unknown>
          : {},
      },
    };
  }
  return openBrowserPage(url, context.scopeKey, context);
}

async function openBrowserPage(url: string, scopeKey: string | null, context: OpenWebTargetContext): Promise<OpenWebTargetResult> {
  const resource = browserResource(context.browserTitle, scopeKey ?? undefined);
  let pageId: string;
  try {
    const owner = workspaceWindowOwner(resource);
    const local = !owner && (!isWorkspaceWindowShell() || workspaceWindowOwns(resource));
    const opened = local ? browserSessionStore.openTarget(url) : null;
    if (opened !== null) {
      pageId = opened;
    } else {
      const { sendBrowserTarget } = await import('./browser-target-relay');
      const result = await sendBrowserTarget(resource, url);
      pageId = result.pageId;
      if (result.label !== 'main') {
        await focusWorkspaceWindow(resource);
        return { status: 'opened', kind: 'browser', pageId };
      }
    }
  } catch (reason) {
    const value = reason as { code?: unknown; params?: unknown };
    return {
      status: 'error',
      error: {
        code: typeof value.code === 'string' ? value.code : 'browser.page.limit_reached',
        params: {},
      },
    };
  }
  if (scopeKey) await context.openResource(resource);
  else window.dispatchEvent(new Event(OPEN_BROWSER_PAGE_EVENT));
  return { status: 'opened', kind: 'browser', pageId };
}
