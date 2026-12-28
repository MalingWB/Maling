import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { reenterAcpSession } from '@/api';
import type {
  AcpAttemptWorkspaceLocator,
  AcpLogRepairVm,
  AcpReentryInput,
  ConversationAttemptLifecycleVm,
} from '@/types';

type Lifecycle = ConversationAttemptLifecycleVm | null;

function turnVersion(lifecycle: Lifecycle): AcpReentryInput['expected'] {
  const acp = lifecycle?.acp;
  if (!acp || acp.liveTurnActivity === 'idle' || !acp.turnId || !acp.operationId
    || acp.revision == null || !Number.isSafeInteger(acp.revision)) return;
  return { turnId: acp.turnId, operationId: acp.operationId, revision: acp.revision };
}

function sameTurn(previous: Lifecycle, current: Lifecycle) {
  return previous?.acp.turnId === current?.acp.turnId
    && previous?.acp.operationId === current?.acp.operationId
    && previous?.acp.revision === current?.acp.revision
    && previous?.acp.liveTurnActivity === current?.acp.liveTurnActivity;
}

interface ReentryNotice {
  locator: AcpAttemptWorkspaceLocator;
  warning?: unknown;
  historyOnly?: boolean;
  maintenancePending?: boolean;
}

export function useAcpSessionReentry(
  locator: AcpAttemptWorkspaceLocator | null,
  lifecycle: RefObject<Lifecycle>,
  onLifecycle: (value: ConversationAttemptLifecycleVm) => void,
  onRefresh: () => void,
  readiness: 'initializing' | 'unknown' | 'ready' = 'ready',
) {
  const handlers = useRef({ onLifecycle, onRefresh, readiness });
  const request = useRef<symbol | null>(null);
  const [awaitingStorage, setAwaitingStorage] = useState<AcpAttemptWorkspaceLocator | null>(null);
  const [notice, setNotice] = useState<ReentryNotice | null>(null);
  useLayoutEffect(() => { handlers.current = { onLifecycle, onRefresh, readiness }; });
  useLayoutEffect(() => () => { request.current = null; }, [locator]);

  const recheck = useCallback(async (wasPending = false, repair?: AcpLogRepairVm) => {
    if (!locator?.projectId?.trim() || (request.current && !repair)) return;
    const phase = handlers.current.readiness;
    const owner = Symbol();
    request.current = owner;
    const target = { ...locator, taskUuid: locator.taskUuid?.trim() || undefined };
    const root = locator.branchId === 'root';
    const initial = lifecycle.current;
    let discovered: Lifecycle = null;
    // The first workspace snapshot and the lookup can arrive in either order.
    // The initial empty slot may only be filled by that exact turn version.
    const ownsResponse = () => request.current === owner && (!root || sameTurn(initial, lifecycle.current)
      || (!initial && !!discovered && sameTurn(discovered, lifecycle.current)));
    try {
      const expected = root && !repair ? turnVersion(initial) : undefined;
      const lookup = root && (!!repair || !initial || (initial.acp.liveTurnActivity !== 'idle' && !expected));
      let result = await reenterAcpSession({
        ...target, expected, refreshLifecycle: lookup || undefined,
      });
      // A snapshot can beat the result. Remember the unfinished lookup even
      // when that snapshot has already advanced the turn version.
      if (result.notReady) {
        if (request.current === owner && phase !== 'ready') setAwaitingStorage(locator);
        return;
      }
      if (lookup) discovered = result.lifecycle ?? null;
      if (!ownsResponse()) return;
      let changed = result.changed || !!repair;
      const observed = turnVersion(discovered);
      // An unfinished publication may itself be waiting on the active turn.
      if (observed) {
        result = await reenterAcpSession({ ...target, expected: observed });
        if (!ownsResponse()) return;
        changed ||= result.changed;
      }
      const snapshot = result.lifecycle ?? discovered;
      if (root && snapshot) handlers.current.onLifecycle(snapshot);
      const warning = result.warning || (result.maintenancePending ? 'acp.log-maintenance-pending' : null);
      setNotice(previous => {
        const historyOnly = result.historyOnly || repair?.historyOnly
          || (previous?.locator === locator && previous.historyOnly);
        if (!warning && !historyOnly) return null;
        return {
          locator, historyOnly, maintenancePending: result.maintenancePending,
          warning: warning ? { code: warning, params: {} } : undefined,
        };
      });
      if (changed || (wasPending && !result.maintenancePending)) handlers.current.onRefresh();
    } catch (warning) {
      // A failed first lookup is not evidence of storage readiness. Keep the
      // warning until a successful check, even when hydration wins the race.
      if (request.current === owner && phase === 'unknown' && !discovered && !repair) {
        setAwaitingStorage(locator);
      }
      if (!ownsResponse()) return;
      if (discovered) handlers.current.onLifecycle(discovered);
      setNotice(previous => ({
        ...(previous?.locator === locator ? previous : null), locator, warning,
        ...(repair && { maintenancePending: true, historyOnly: repair.historyOnly }),
      }));
    } finally {
      if (request.current === owner) request.current = null;
    }
  }, [lifecycle, locator]);

  // A notReady reply may arrive after the ready render.
  // In that case the pending locator itself wakes up the check.
  const pending = awaitingStorage === locator;
  const deferred = readiness === 'initializing' || (pending && readiness !== 'ready');
  useEffect(() => {
    if (deferred) return;
    let active = true;
    // Strict Mode remounts effects in the same tick. Send only for the surviving owner.
    queueMicrotask(() => { if (active) void recheck(); });
    return () => { active = false; };
  }, [deferred, pending, recheck]);
  function deferPublication(warning: unknown) {
    if (!locator) return;
    request.current = null;
    setNotice(previous => ({
      ...(previous?.locator === locator ? previous : null), locator, maintenancePending: true, warning,
    }));
  }
  return { notice: notice?.locator === locator ? notice : null, recheck, deferPublication };
}
