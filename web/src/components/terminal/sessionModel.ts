import type { TFunction } from 'i18next';
import type { ComposerTerminalScope, ConnectionRefVm, ServerConnectionVm, TerminalSessionVm } from '@/types';

/** Session ceiling, mirrored from the backend `MAX_TERMINAL_SESSIONS`. The
 *  backend enforces the real limit; this drives the disabled state and hint. */
export const MAX_TERMINAL_SESSIONS = 8;

export function isTerminalSessionLimitReached(count: number, limit: number): boolean {
  return count >= limit;
}

/** Short label for the session tab bar. Local sessions are titled by the
 *  working-directory basename so a workspace root is recognizable at a glance;
 *  remote sessions carry the backend `连接名 (host:port)` label. */
export function sessionLabel(t: TFunction, session: TerminalSessionVm, index: number): string {
  if (session.kind === 'remote') {
    return session.label?.trim() || t('terminal.sessionLabel', { index: index + 1 });
  }
  const cwd = session.cwd?.trim();
  if (cwd) {
    const segments = cwd.split(/[\\/]/u).filter(Boolean);
    return segments[segments.length - 1] ?? cwd;
  }
  return t('terminal.localLabel');
}

/** Maps a structured backend terminal error code to a `terminal.failed.*` i18n
 *  key. Copy never lives in the backend; the frontend owns all terminal copy. */
const TERMINAL_FAILED_KEYS: Record<string, string> = {
  'terminal.session-not-found': 'terminal.failed.sessionNotFound',
  'terminal.session-limit': 'terminal.failed.sessionLimit',
  'terminal.jump-forward-failed': 'terminal.failed.jumpForwardFailed',
  'terminal.auth-required': 'terminal.failed.authRequired',
  'terminal.credential-missing': 'terminal.failed.credentialMissing',
  'terminal.ssh-auth-failed': 'terminal.failed.authFailed',
  'terminal.host-key-mismatch': 'terminal.failed.hostKeyMismatch',
  'terminal.connect-timeout': 'terminal.failed.connectTimeout',
  'terminal.connection-lost': 'terminal.failed.connectionLost',
  'terminal.channel-open-failed': 'terminal.failed.channelFailed',
  'terminal.local-start-failed': 'terminal.failed.localStartFailed',
  'terminal.invalid-cwd': 'terminal.failed.invalidCwd',
  'terminal.io': 'terminal.failed.io',
};

export function terminalFailedKey(code: string | null | undefined): string | null {
  return code ? TERMINAL_FAILED_KEYS[code] ?? null : null;
}

export function terminalFailedMessage(t: TFunction, code: string | null | undefined): string {
  const key = terminalFailedKey(code);
  return key ? t(key) : t('terminal.error');
}

// The list and a newly saved row both carry a gateway ID. Resolve it from
// this same list without copying credential information into a conversation.
export function connectionRef(row: ServerConnectionVm, gateway?: ServerConnectionVm): ConnectionRefVm {
  const { id, name, host, port, username, authMethod, env, jumpRef } = row;
  const jumpRoute = gateway && gateway.id === jumpRef && !gateway.jumpRef
    ? { host: gateway.host, port: gateway.port, username: gateway.username, authMethod: gateway.authMethod }
    : undefined;
  return { id, name, host, port, username, authMethod, env, jumpRef, jumpRoute };
}

export function sameConnectionSpec(a: ConnectionRefVm, b: ConnectionRefVm) {
  const x = a.jumpRoute;
  const y = b.jumpRoute;
  return a.id === b.id && a.name === b.name && a.host === b.host && a.port === b.port
    && a.username === b.username && a.env === b.env && a.authMethod === b.authMethod
    && (a.jumpRef ?? null) === (b.jumpRef ?? null)
    && (!a.jumpRef || (!!x && !!y && x.host === y.host && x.port === y.port
      && x.username === y.username && x.authMethod === y.authMethod));
}

/** A manual shell, a different run or an earlier server configuration cannot qualify. */
export function matchesConversationTerminal(session: TerminalSessionVm, scope: ComposerTerminalScope, row: ConnectionRefVm) {
  const target = session.conversation;
  if (!target || session.kind !== 'remote' || session.status === 'Closed' || !sameConnectionSpec(target.connection, row)) return false;
  if (scope.kind === 'draft') return !session.origin && target.projectId === scope.projectId;
  return target.projectId === scope.origin.projectId && session.origin?.projectId === scope.origin.projectId
    && session.origin.taskId === scope.origin.taskId && session.origin.runId === scope.origin.runId;
}
