import { useCallback, useEffect, useRef } from 'react';
import { cancelAgentProbe, probeAgent } from '@/api';
import type { AgentProbeOutcome } from '@/types';

type HealthCheck = {
  requestId: string;
  users: number;
  result: Promise<AgentProbeOutcome>;
};

// Health is global to the Agent. A selection and a visible management page
// can share a request even when their composers are in different projects.
const active = new Map<string, HealthCheck>();

export function observeAgentHealth(agentType: string, reason: 'management' | 'selection') {
  const existing = active.get(agentType);
  const requestId = existing?.requestId ?? crypto.randomUUID();
  const check = existing ?? {
    requestId, users: 0,
    result: probeAgent(agentType, requestId, reason).finally(() => {
      if (active.get(agentType)?.requestId === requestId) active.delete(agentType);
    }),
  };
  check.users++;
  active.set(agentType, check);
  return {
    result: check.result,
    release() {
      if (--check.users || active.get(agentType) !== check) return;
      active.delete(agentType);
      void cancelAgentProbe(requestId).catch(() => console.warn('Failed to release Agent health check'));
    },
  };
}

export function useProbeSelectedAgent(scope?: string) {
  const pending = useRef(new Map<string, () => void>());
  useEffect(() => {
    const checks = pending.current;
    return () => {
      for (const release of checks.values()) release();
      checks.clear();
    };
  }, [scope]);
  return useCallback((agentType: string) => {
    if (!agentType || pending.current.has(agentType)) return;
    const { release, result } = observeAgentHealth(agentType, 'selection');
    pending.current.set(agentType, release);
    void result.catch(() => console.warn('Agent selection check interrupted')).finally(() => {
      if (pending.current.get(agentType) === release) pending.current.delete(agentType);
    });
  }, []);
}
