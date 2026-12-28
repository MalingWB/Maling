import type { AppErrorVm, DeliveryStopDetail, LocalDeliveryDraftVm, RemoteDeliveryOutcomeVm } from '@/types';

const FILE_STOP_CODE = 'delivery_file';

export function errorCode(error: unknown): string | null {
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

/** Never resume a partial submission. A corrected result must arrive as a new draft. */
export function canSubmit(result: RemoteDeliveryOutcomeVm | LocalDeliveryDraftVm) {
  return result.resubmittable && result.submission.state === 'none' && !result.missingResult && !!result.conclusion
    && !('staleAfterChange' in result && result.staleAfterChange);
}

/** A stop as the shared error display reads it; file stops share one message. */
export function stopError(detail: DeliveryStopDetail | undefined): AppErrorVm | null {
  if (!detail) return null;
  const { code, ...params } = detail;
  return { code: code.startsWith(FILE_STOP_CODE) ? 'delivery.file' : code, params };
}
