import type { TFunction } from 'i18next';
import { displayAppError } from '@/i18n';

const WORKSPACE_FILE_CODE_PREFIX = 'workspace-file.';

type AppErrorLike = { code?: unknown; params?: unknown };

/** `workspace.filesPanel.errors.<code>` for file-domain codes, so every surface shows the same copy. */
export function workspaceFileErrorMessage(t: TFunction, reason: unknown, fallbackCode = 'workspace-file.read-failed'): string {
  const error = (reason && typeof reason === 'object' ? reason : {}) as AppErrorLike;
  const code = typeof error.code === 'string' ? error.code : fallbackCode;
  if (!code.startsWith(WORKSPACE_FILE_CODE_PREFIX)) return displayAppError(t, reason);
  const params = error.params && typeof error.params === 'object' ? (error.params as Record<string, unknown>) : {};
  return t(`workspace.filesPanel.errors.${code}`, { defaultValue: '', ...params }) || displayAppError(t, reason);
}

export function workspaceFileErrorKey(code: string): string {
  return `workspace.filesPanel.errors.${code}`;
}
