import { useCallback, useState } from 'react';
import type { DocumentFileSnapshotVm } from '@/types';

export interface DocumentViewerProps { snapshot: DocumentFileSnapshotVm; className?: string }

/** A grant authorizes a read; it is not the identity of the resulting bytes. */
export function documentPreviewKey({ locator, revision }: DocumentFileSnapshotVm) {
  return JSON.stringify([locator.projectId, locator.canonicalPath, revision.contentHash]);
}

/** Owned by one mounted document revision. Retry a failed read with the latest grant, but
 * rotation alone must not tear down a successfully rendered document. No bytes are cached here. */
export function useDocumentPreviewLoad(grantToken: string) {
  const [result, setResult] = useState<{ token: string; error: string | null } | null>(null);
  const token = result?.error === null ? result.token : grantToken;
  const error = result?.token === token ? result.error : null;
  const status = result?.token !== token ? 'loading' : error ? 'error' : 'ready';
  const finish = useCallback((error: string | null) => setResult({ token, error }), [token]);
  return { token, finish, status, error };
}
