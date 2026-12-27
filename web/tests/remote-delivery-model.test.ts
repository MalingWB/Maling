import { describe, expect, it } from 'vitest';
import i18n, { displayAppError } from '@/i18n';
import type { DraftFieldVm, LocalDeliveryDraftVm } from '@/types';
import {
  buildDraftInput, canEdit, canSubmit, createFormState, evaluateDraft, mayDuplicate, newDefect, released, stopError, willCreateDefect,
  type DraftFormState,
} from '@/components/conversation/deliveryRevisionModel';

const BUG_A = '11111111-1111-4111-8111-111111111111';
const BUG_B = '22222222-2222-4222-8222-222222222222';
const defect = { ordinal: 0, title: 'Retry bug', severity: 'major' as const, foundStage: 'test' as const };
const field = (key: string, kind: DraftFieldVm['kind'], extra: Partial<DraftFieldVm> = {}): DraftFieldVm =>
  ({ key, kind, required: false, options: [], frozen: false, ...extra });
function draft(overrides: Partial<LocalDeliveryDraftVm> = {}): LocalDeliveryDraftVm {
  return {
    remoteTaskId: 'task', revision: 3, missingResult: false, conclusion: 'fail', fields: [], attachments: [], defects: [],
    bugIds: [], bugIdCount: 0, confirmed: false, submission: { state: 'none' }, created: [], writable: true, resubmittable: true, ...overrides,
  };
}
const edit = (form: DraftFormState, patch: Partial<DraftFormState>): DraftFormState => ({ ...form, ...patch });
const typed = (values: Record<string, string>, patch: Partial<DraftFormState> = {}): Partial<DraftFormState> =>
  ({ ...patch, fieldValues: new Map(Object.entries(values)) });
const verdict = (source: LocalDeliveryDraftVm, form: DraftFormState, expected: object) =>
  expect(evaluateDraft(source, form)).toMatchObject(expected);

describe('delivery draft model', () => {
  it('applies the claimed node rules to both manual edits and resubmissions', () => {
    const source = draft({ canFail: false, requireOutput: true, reason: 'not ready', note: 'result' });
    const form = createFormState(source);
    expect(canSubmit(source)).toBe(false);
    verdict(source, form, { valid: false });
    verdict(source, edit(form, { conclusion: 'pass', note: '  ' }), { valid: false });
    verdict(source, edit(form, { conclusion: 'pass', note: 'result' }), { valid: true });
    verdict(source, edit(form, { conclusion: 'blocked', blockCategory: 'other', note: '' }), { valid: true });
    expect(canSubmit({ ...source, conclusion: 'pass', note: ' ' })).toBe(false);
    expect(canSubmit({ ...source, conclusion: 'blocked', note: undefined })).toBe(true);
  });

  it('buildDraftInput sends the whole draft per conclusion and omits fail-only and blocked-irrelevant parts', () => {
    const source = draft({
      reason: 'Fails', note: 'Note', bugIds: [BUG_A], defects: [defect],
      fields: [field('summary', 'text'), field('score', 'number'), field('status', 'enum', { options: ['ok', 'risky'] })],
    });
    const form = edit(createFormState(source), typed({ summary: 'New summary', score: ' 4.5 ', status: 'risky' }));
    const fields = { summary: 'New summary', score: 4.5, status: 'risky' };
    expect(buildDraftInput(source, form)).toEqual({
      conclusion: 'fail', fields, reason: 'Fails', note: 'Note', bugIds: [BUG_A],
      defects: [{ title: 'Retry bug', severity: 'major', foundStage: 'test' }],
    });
    // A pass keeps the completion fields and the note; a block is made of its category, issue and reason only.
    expect(buildDraftInput(source, edit(form, { conclusion: 'pass' }))).toEqual({ conclusion: 'pass', fields, note: 'Note' });
    expect(buildDraftInput(source, edit(form, { conclusion: 'blocked', blockCategory: 'issue', blockIssueId: ` ${BUG_B}` })))
      .toEqual({ conclusion: 'blocked', blockCategory: 'issue', blockIssueId: BUG_B, reason: 'Fails' });
    // Whitespace-only parts are left out; nothing is sent before a conclusion is chosen.
    expect(buildDraftInput(source, edit(form, { note: ' ', bugIdsText: ' ', defects: [] })))
      .toEqual({ conclusion: 'fail', fields, reason: 'Fails' });
    expect(buildDraftInput(source, edit(form, { conclusion: '' }))).toBeNull();
  });

  it('sends a stored defect description back unchanged, while a defect the user adds carries none', () => {
    const description = '1. Retry the refund twice.\n2. The balance drops twice.';
    const source = draft({ reason: 'Why', defects: [{ ...defect, description }] });
    const form = createFormState(source);
    // The Agent's text alone makes nothing changed.
    verdict(source, form, { valid: true, changed: false });
    // Another field of the defect is edited: its description is still sent as it was stored.
    const edited = edit(form, { defects: [{ ...form.defects[0], severity: 'critical' }, newDefect()] });
    expect(buildDraftInput(source, edited)!.defects).toEqual([
      { title: 'Retry bug', severity: 'critical', foundStage: 'test', description },
      { title: '', severity: 'major', foundStage: 'test' },
    ]);
  });

  it('frozen fields echo their current value and editable fields follow their kind, including prototype-named keys', () => {
    const source = draft({ fields: [
      field('material', 'file', { current: 'local-material.bin', frozen: true }), field('due', 'date'), field('link', 'link'),
      field('evidence', 'file'), field('detail', 'long'), field('__proto__', 'text', { required: true }),
    ] });
    const form = edit(createFormState(source), { fieldValues: new Map([
      ['material', 'pointed-elsewhere.bin'], ['due', ' 2026-12-23 '], ['link', ' https://example.com/report '],
      ['evidence', ` ${BUG_A} `], ['detail', '  keep as typed  '], ['__proto__', 'safe'],
    ]) });
    const { fields } = buildDraftInput(source, form)!;
    expect(Object.prototype.hasOwnProperty.call(fields, '__proto__')).toBe(true);
    expect(fields).toEqual(Object.fromEntries([
      ['material', 'local-material.bin'], ['due', '2026-12-23'], ['link', 'https://example.com/report'],
      ['evidence', BUG_A], ['detail', '  keep as typed  '], ['__proto__', 'safe'],
    ]));
    // A frozen field is never editable, so it has no place in the form.
    expect(createFormState(source).fieldValues.has('material')).toBe(false);
  });

  it('evaluateDraft flags format issues, missing required parts and unchanged input', () => {
    const source = draft({ reason: 'Why', fields: [field('due', 'date', { required: true }), field('link', 'link')] });
    const form = createFormState(source);
    verdict(source, form, { valid: false, hasFormatIssue: false, changed: false });
    const dated = edit(form, typed({ due: '2026-12-23' }));
    verdict(source, dated, { valid: true, hasFormatIssue: false, changed: true });
    // Entered content that does not parse is reported; a part still missing only disables saving.
    verdict(source, edit(form, typed({ due: '2026/12/23' })), { valid: false, hasFormatIssue: true, changed: true });
    verdict(source, edit(dated, typed({ due: '2026-12-23', link: 'example.com' })), { valid: false, hasFormatIssue: true });
    const blocked = edit(dated, { conclusion: 'blocked', reason: ' ', blockCategory: '' });
    verdict(source, blocked, { valid: false, hasFormatIssue: false });
    verdict(source, edit(blocked, { blockCategory: 'issue', blockIssueId: 'nope' }), { valid: false, hasFormatIssue: true });
    verdict(source, edit(blocked, { reason: 'Waiting', blockCategory: 'issue', blockIssueId: BUG_B }), { valid: true, changed: true });
    const failing = draft({ reason: 'Why', defects: [defect] });
    const failingForm = createFormState(failing);
    verdict(failing, failingForm, { valid: true, changed: false });
    verdict(failing, edit(failingForm, { bugIdsText: `${BUG_A}, ${BUG_A}` }), { valid: false, hasFormatIssue: true });
    verdict(failing, edit(failingForm, { reason: '' }), { valid: false, hasFormatIssue: false });
  });

  it('duplicate warning, create hints and write gates derive from the returned draft', () => {
    const proposals = [defect, { ...defect, ordinal: 1, title: 'Timeout bug' }];
    const unknown = draft({
      defects: proposals, resubmittable: false,
      created: [{ kind: 'defect', ordinal: 0, title: 'Retry bug' }, { kind: 'upload', field: 'log' }],
      submission: {
        state: 'unknown', step: 'upload', field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' },
      },
    });
    expect([
      mayDuplicate(unknown.submission), mayDuplicate({ state: 'unknown', step: 'conclusion' }), mayDuplicate({ state: 'failed', step: 'upload' }),
    ]).toEqual([true, false, false]);
    // Only the proposal nothing matches is announced; a first submission carries no hint at all.
    expect(proposals.map(proposal => willCreateDefect(unknown, proposal))).toEqual([false, true]);
    expect(willCreateDefect(draft({ defects: proposals }), proposals[1])).toBe(false);
    // Edits and submits need a writable draft the desktop still takes a submission for. That is the
    // desktop's word: the state alone is not read for it, since remote writes end a resubmission too.
    expect([canEdit(unknown), canEdit(draft({ resubmittable: false })), canEdit(draft({ writable: false })),
      canEdit(draft({ submission: { state: 'failed', step: 'verify' } })), canEdit(draft({ submission: { state: 'sending' } }))]).toEqual([false, false, false, true, true]);
    // A submit additionally needs a conclusion, and confirmed proposals when there are any.
    expect([canSubmit(unknown), canSubmit(draft({ resubmittable: false })), canSubmit(draft({ defects: proposals })),
      canSubmit(draft({ defects: proposals, confirmed: true })), canSubmit(draft({ missingResult: true }))]).toEqual([false, false, false, true, false]);
  });

  it('a released delivery explains itself instead of asking for a duplicate check', () => {
    const stoppedAt = (code: string) => ({ state: 'unknown' as const, step: 'upload' as const, field: 'report', detail: { code } });
    for (const code of ['delivery.released', 'delivery.remote_ended']) {
      expect(released(stoppedAt(code)), code).toBe(true);
      expect(mayDuplicate(stoppedAt(code)), code).toBe(false);
    }
    expect(released(stoppedAt('delivery.upload_unknown'))).toBe(false);
    expect(released({ state: 'unknown' })).toBe(false);
    // An upload whose outcome is merely unknown still asks for the check.
    expect(mayDuplicate(stoppedAt('delivery.upload_unknown'))).toBe(true);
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
      'delivery.send_rejected', 'delivery.send_unknown', 'delivery.released', 'delivery.remote_ended', 'delivery_file']) {
      const shown = displayAppError(i18n.t, stopError({ code, field: 'report', ordinal: 2 }));
      expect(shown, code).not.toBe(unexpected);
      expect(shown, code).toBe(i18n.t(`errors.${code.startsWith('delivery_file') ? 'delivery.file' : code}`, { field: 'report', ordinal: 2 }));
    }
  });
});
