import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import type { RemoteQueueLocator } from '@/types';

export type BoardScope = Pick<RemoteQueueLocator, 'workspaceId' | 'bindingGeneration'>;
export type AccessLost = (reason: 'workspace' | 'token' | 'runtime' | number) => void;

export function checkBoardScope(expected: BoardScope, actual: BoardScope) {
  if (actual.bindingGeneration > expected.bindingGeneration) throw new BindingReplaced(actual.bindingGeneration);
  if (actual.workspaceId !== expected.workspaceId || actual.bindingGeneration !== expected.bindingGeneration) {
    throw new Error('Unexpected board scope');
  }
}

class BindingReplaced extends Error {
  constructor(readonly generation: number) { super(); }
}

export function readFailure(error: unknown, onAccessLost?: AccessLost) {
  if (error instanceof BindingReplaced) onAccessLost?.(error.generation);
  const code = error && typeof error === 'object' && 'code' in error ? error.code : null;
  if (code === 'multica.token-invalid') onAccessLost?.('token');
  if (code === 'multica.runtime-offline') onAccessLost?.('runtime');
  if (code === 'multica.auth-failed' || code === 'multica.workspace-not-found') onAccessLost?.('workspace');
  return code === 'multica.node-delivery-unavailable' || code === 'multica.runtime-offline' ? 'unavailable' : 'error';
}

// Single-flight normally drains a queued refresh even after an error. A lost
// binding must instead terminate the entire flight and reach its latest waiter.
export function runScopedRead<T>(flights: RefreshSingleFlight, key: string, request: () => Promise<T>,
  refresh: boolean, current: () => boolean) {
  return flights.run(key, async () => {
    if (!current()) throw new Error('Retired task read');
    try {
      return await request();
    } catch (error) {
      let revoked = false;
      const status = readFailure(error, () => { revoked = true; });
      if (revoked || status === 'unavailable') flights.invalidate(key);
      throw error;
    }
  }, refresh);
}

export interface ReadState<T> {
  key: string;
  status: 'loading' | 'error' | 'unavailable' | 'ready';
  value?: T;
}

// The view key identifies the retained window. The flight key identifies the
// exact page, including the registration, cursor and direction for continuations.
export function useTaskRead<T>(onAccessLost?: AccessLost) {
  const [state, setState] = useState<ReadState<T>>();
  const flights = useRef<RefreshSingleFlight | null>(null);
  const sequence = useRef(0);
  useLayoutEffect(() => () => { ++sequence.current; }, []);
  const load = useCallback(async (key: string, request: () => Promise<T>, refresh = false,
    page?: { flightKey: string; merge: (value: T) => T }) => {
    const current = ++sequence.current;
    setState(previous => ({ key, status: 'loading', value: previous?.key === key ? previous.value : undefined }));
    try {
      flights.current ??= new RefreshSingleFlight();
      const value = await runScopedRead(flights.current, page?.flightKey ?? key, request, refresh, () => current === sequence.current);
      if (current === sequence.current) setState({ key, status: 'ready', value: page ? page.merge(value) : value });
    } catch (error) {
      if (current !== sequence.current) return;
      const status = readFailure(error, onAccessLost);
      if (status === 'unavailable') flights.current = null;
      setState(previous => ({ key, status, value: status === 'error' ? previous?.value : undefined }));
    }
  }, [onAccessLost]);
  const retireFlights = useCallback(() => { flights.current = null; }, []);
  const invalidate = useCallback(() => {
    ++sequence.current;
    retireFlights();
    setState(previous => previous && { key: previous.key, status: 'unavailable' });
  }, [retireFlights]);
  return { state, load, invalidate, retireFlights };
}
