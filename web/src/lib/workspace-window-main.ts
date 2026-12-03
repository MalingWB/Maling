import { useEffect, useRef } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { isTauriRuntime, invokeCommand } from '@/api/shared';
import type { ConversationPage } from '@/types';
import { rightWorkspaceReducer, type ConversationWorkspaceStore } from '@/components/workspace/right-workspace-context';
import { acceptPanel, workspaceWindowOwner, focusWorkspaceWindow, openWorkspaceWindow, watchWorkspaceWindows, type PanelEnvironment, type PanelOpenRequest, type PanelReturnKey, type PanelReturnRequest } from './workspace-detached';

export function presentWorkspaceWindow(
  store: ConversationWorkspaceStore,
  { resource, environment }: PanelOpenRequest,
  reveal: boolean,
  navigate: (page: ConversationPage, environment: PanelEnvironment) => void,
) {
  const scope = environment.scope;
  if (scope && !(resource.kind === 'browser' && environment.page.kind === 'browser')) {
    const previous = store.peek(scope);
    if (reveal) {
      const tree = resource.kind === 'file' && previous.tabs.find(tab => tab.kind === 'file-browser' && tab.projectId === resource.projectId);
      const standaloneFile = Boolean(tree && workspaceWindowOwner(tree));
      store.save(scope, rightWorkspaceReducer(previous, { type: 'open', resource, standaloneFile }));
      store.openWorkspace(scope, { explicit: true });
    } else if (previous.tabs.some(tab => tab.key === resource.key)) {
      store.save(scope, rightWorkspaceReducer(previous, { type: 'synchronize', resource }));
    }
  }
  if (reveal) navigate(environment.page, environment);
  if (scope) store.publishWindowRestore(scope.key);
}

export function useWorkspaceWindowMain(
  store: ConversationWorkspaceStore,
  navigate: (page: ConversationPage, environment: PanelEnvironment) => void,
) {
  const callbacks = useRef(navigate);
  callbacks.current = navigate;
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    const pending = new Map<string, { label: string; cancellation: AbortController }>();
    const stop = async () => {
      const main = getCurrentWebview();
      const present = (request: PanelOpenRequest, reveal: boolean) => presentWorkspaceWindow(store, request, reveal, callbacks.current);
      const listeners = await Promise.all([
        main.listen<PanelReturnKey>('workspace-window-return-cancelled', ({ payload }) => {
          const request = pending.get(payload.requestId);
          if (request?.label === payload.label) {
            pending.delete(payload.requestId);
            request.cancellation.abort();
          }
        }),
        main.listen<PanelReturnRequest>('workspace-window-return', async ({ payload }) => {
          if (disposed || pending.has(payload.requestId)) return;
          const { label, requestId, reveal, data } = payload;
          const returning = { label, requestId };
          const cancellation = new AbortController();
          const { signal } = cancellation;
          pending.set(requestId, { label, cancellation });
          try {
            await invokeCommand('workspace_window_claim_return', returning);
            signal.throwIfAborted();
            let rollback: void | (() => void) = undefined;
            let accepted = false;
            let failureCode: string | null = null;
            try {
              rollback = await acceptPanel(data, { signal, returning });
              accepted = true;
            } catch (reason) {
              const failure = reason as { code?: unknown } | undefined;
              if (typeof failure?.code === 'string') failureCode = failure.code;
            }
            try {
              signal.throwIfAborted();
              await invokeCommand('workspace_window_ack_return', { ...returning, accepted, failureCode, reveal });
            } catch {
              rollback?.();
              return;
            }
            if (accepted) present(data, reveal);
          } catch {
            // A return that already expired cannot publish a new projection.
          } finally {
            pending.delete(requestId);
          }
        }),
        main.listen<PanelOpenRequest>('workspace-window-open-resource', async ({payload}) => {
          if (disposed || await focusWorkspaceWindow(payload.resource)) return;
          if (payload.review) {
            const { diffReviewStore } = await import('@/components/workspace/source-control/diff-review-store');
            diffReviewStore.save(payload.review);
          }
          if (payload.resource.kind === 'file') {
            await openWorkspaceWindow(payload.resource, payload.environment);
          } else {
            present(payload, true);
          }
        }),
      ]);
      void watchWorkspaceWindows().catch(() => {});
      return listeners;
    };
    const ready = stop();
    return () => {
      disposed = true;
      for (const request of pending.values()) request.cancellation.abort();
      pending.clear();
      void ready.then((listeners) => listeners.forEach((unlisten) => unlisten())).catch(() => {});
    };
  }, [store]);
}
