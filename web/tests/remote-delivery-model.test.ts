import { describe, expect, it } from 'vitest';
import i18n, { displayAppError } from '@/i18n';
import { canSubmit, stopError } from '@/components/conversation/deliveryRevisionModel';
import type { RemoteDeliveryOutcomeVm } from '@/types';

const current: RemoteDeliveryOutcomeVm = {
  revision: 2, conclusion: 'fail', missingResult: false, resubmittable: true, submission: { state: 'none' },
};

describe('remote delivery projection', () => {
  it('allows only a valid result with explicit authority and no previous submission', () => {
    expect(canSubmit(current)).toBe(true);
    expect(canSubmit({ ...current, conclusion: null })).toBe(false);
    expect(canSubmit({ ...current, missingResult: true })).toBe(false);
    expect(canSubmit({ ...current, resubmittable: false })).toBe(false);
    for (const state of ['sending', 'accepted', 'failed', 'unknown'] as const) {
      expect(canSubmit({ ...current, submission: { state } })).toBe(false);
    }
  });

  it('stopError maps file stop codes to the shared message and keeps other codes and params', () => {
    expect(stopError(undefined)).toBeNull();
    expect(stopError({ code: 'delivery.upload_rejected', field: 'report' }))
      .toEqual({ code: 'delivery.upload_rejected', params: { field: 'report' } });
    expect(stopError({ code: 'delivery_file', reason: 'delivery_file_io' }))
      .toEqual({ code: 'delivery.file', params: { reason: 'delivery_file_io' } });
    // Every stop the desktop records reads as its own sentence, never as the unexpected-error fallback.
    const unexpected = i18n.t('errors.app.unexpected', { message: '' });
    for (const code of ['delivery.interrupted', 'delivery.verification.unavailable', 'delivery.verification.unverified',
      'delivery.upload_rejected', 'delivery.upload_unknown', 'delivery.create_defect_rejected', 'delivery.create_defect_unknown',
      'delivery.send_rejected', 'delivery.send_unknown', 'delivery.released', 'delivery.remote_ended', 'delivery.stale_after_change', 'delivery_file']) {
      const shown = displayAppError(i18n.t, stopError({ code, field: 'report', ordinal: 2 }));
      expect(shown, code).not.toBe(unexpected);
      expect(shown, code).toBe(i18n.t(`errors.${code.startsWith('delivery_file') ? 'delivery.file' : code}`, { field: 'report', ordinal: 2 }));
    }
  });
});
