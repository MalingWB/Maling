import { useSyncExternalStore } from 'react';

/**
 * Where the shell should go. Pages are named semantically because the shell maps them per UI mode
 * (settings is a conversation page in the conversation mode and a primary module in the workbench).
 */
export type NavigationDestination = { page: 'settings' };

/**
 * A request for the app shell to navigate. `pushRoute` only rewrites the URL; the shell owns the
 * mode, module and page state, so features outside the shell (file menus, panels) ask it here and
 * the shell applies everything as one navigation transaction.
 */
export interface NavigationRequest {
  /** Distinguishes repeated requests to the same target so each one is applied. */
  id: number;
  destination: NavigationDestination;
  /** DOM id to scroll into view once the page has rendered (for example a settings section). */
  anchor: string | null;
}

let nextId = 1;
let current: NavigationRequest | null = null;
const listeners = new Set<() => void>();

export function requestNavigation(destination: NavigationDestination, anchor: string | null = null): void {
  current = { id: nextId++, destination, anchor };
  listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

/** The latest request; the shell applies it and the target page may reveal its anchor. */
export function useNavigationRequest(): NavigationRequest | null {
  const snapshot = () => current;
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}
