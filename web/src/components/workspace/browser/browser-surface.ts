import { browserWorkspaceResourceKey, type BrowserWorkspaceResource } from '../right-workspace-context';

export const OPEN_BROWSER_PAGE_EVENT = 'gold-band:open-browser-page';

export function browserResource(title: string, scopeKey = browserWorkspaceResourceKey()): BrowserWorkspaceResource {
  return { kind: 'browser', key: browserWorkspaceResourceKey(), scopeKey, title, description: null, attention: false };
}
