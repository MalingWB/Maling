import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { getAcpRawFrames } from '@/api';
import type { AcpAttemptWorkspaceLocator, AcpRawFramePageVm, AcpRawFrameQueryInput } from '@/types';

const firstPage: AcpRawFrameQueryInput = { page: 0, pageSize: 100, order: 'desc' };

export function useAcpRawFrames(locator: AcpAttemptWorkspaceLocator) {
  const { projectId, taskId, taskUuid, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId, branchId } = locator;
  const [page, setPage] = useState<AcpRawFramePageVm | null>(null);
  const [query, setQuery] = useState(firstPage);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const latest = useRef<{ query: AcpRawFrameQueryInput } | null>(null);
  const load = useCallback(async (nextQuery = firstPage) => {
    const request = { query: nextQuery };
    latest.current = request;
    setLoading(true);
    setError(null);
    try {
      const next = await getAcpRawFrames(
        projectId, taskId, runId, roundId, nodeId, attemptId, nextQuery, outerNodeId, outerAttemptId,
      );
      if (request !== latest.current) return;
      setPage(next);
      setQuery({
        page: next.page, pageSize: next.pageSize, order: next.order, search: next.search ?? undefined,
        kind: next.kind ?? undefined, direction: next.direction ?? undefined,
      });
    } catch (reason) {
      if (request === latest.current) setError(reason);
    } finally {
      if (request === latest.current) setLoading(false);
    }
  }, [projectId, taskId, taskUuid, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId, branchId]);

  useLayoutEffect(() => {
    setPage(null);
    setQuery(firstPage);
    setLoading(false);
    setError(null);
    return () => { latest.current = null; };
  }, [load]);

  const refresh = () => load({ ...(latest.current?.query ?? firstPage), page: 0 });
  return { page, query, error, loading, load, refresh };
}
