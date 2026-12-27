import type {
  AppErrorVm, DeliveryStopDetail, DefectInput, DraftFieldVm, DraftInput, LocalDeliveryDraftVm, LocalPendingBlockCategory,
  LocalPendingConclusion, LocalPendingDefectSeverity, LocalPendingFoundStage, RemoteDeliveryOutcomeVm,
  RemoteSubmissionOutcomeVm,
} from '@/types';

export interface DefectDraft {
  key: number;
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
  /** The Agent's text of a stored defect, kept as it is; a defect the user adds has none. */
  description?: string;
}

/** What the editor holds; it is dropped when the edit layer unmounts. */
export interface DraftFormState {
  conclusion: LocalPendingConclusion | '';
  blockCategory: LocalPendingBlockCategory | '';
  blockIssueId: string;
  /** Editable fields only, keyed by field key; the value is the raw input. */
  fieldValues: Map<string, string>;
  reason: string;
  note: string;
  bugIdsText: string;
  /** Keys only increase, so removing a row keeps the focus of the others. */
  defects: DefectDraft[];
}

export interface DraftEvaluation {
  valid: boolean;
  hasFormatIssue: boolean;
  changed: boolean;
  input: DraftInput | null;
}

export const MAX_DEFECTS = 20;
export const CONCLUSIONS: readonly LocalPendingConclusion[] = ['pass', 'fail', 'blocked'];
export const SEVERITIES: readonly LocalPendingDefectSeverity[] = ['blocker', 'critical', 'major', 'minor', 'trivial'];
export const FOUND_STAGES: readonly LocalPendingFoundStage[] = ['dev', 'test', 'regression', 'production'];
export const BLOCK_CATEGORIES: readonly LocalPendingBlockCategory[] = ['upstream', 'issue', 'other'];
const UUID_PATTERN = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const NIL_UUID = /^0{8}-0{4}-0{4}-0{4}-0{12}$/;
const FILE_STOP_CODE = 'delivery_file';
let defectKeys = 0;

export function errorCode(error: unknown): string | null {
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

function parseBugIds(text: string): string[] {
  return text.split(/[\s,]+/).map(token => token.trim()).filter(Boolean);
}

function validUuid(raw: string) {
  const text = raw.trim();
  return UUID_PATTERN.test(text) && !NIL_UUID.test(text);
}

function validLink(raw: string) {
  const text = raw.trim();
  if (!/^https?:\/\//i.test(text) || /[\s\\]/.test(text)) return false;
  const rest = text.slice(text.indexOf('://') + 3);
  if (!rest || rest.startsWith('/')) return false;
  try {
    const url = new URL(text);
    return (url.protocol === 'http:' || url.protocol === 'https:') && Boolean(url.host);
  } catch {
    return false;
  }
}

function validDate(raw: string) {
  const text = raw.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(text)) {
    const time = Date.parse(`${text}T00:00:00Z`);
    return Number.isFinite(time) && new Date(time).toISOString().slice(0, 10) === text;
  }
  return /^\d{4}-\d{2}-\d{2}T/.test(text) && /(?:Z|[+-]\d{2}:\d{2})$/.test(text)
    && Number.isFinite(Date.parse(text));
}

function fieldValueValid(field: DraftFieldVm, raw: string) {
  if (field.frozen) return true;
  if (field.kind === 'enum') return raw ? field.options.includes(raw) : !field.required;
  const trimmed = raw.trim();
  if (!trimmed) return !field.required;
  if (field.kind === 'number') return Number.isFinite(Number(trimmed));
  if (field.kind === 'date') return validDate(raw);
  if (field.kind === 'link') return validLink(raw);
  if (field.kind === 'file') return validUuid(raw) || validLink(raw);
  return true;
}

/** Defects an earlier submission already created remotely fix the conclusion to fail. */
export function lockedConclusion(draft: LocalDeliveryDraftVm) {
  return draft.created.some(fact => fact.kind === 'defect');
}

/** A block carries no attachment, so a draft with one cannot become blocked. */
export function lockedBlocked(draft: LocalDeliveryDraftVm) {
  return draft.attachments.length > 0;
}

/** What a pending row and a draft both know about a submission. */
export type SubmissionState = Pick<RemoteSubmissionOutcomeVm, 'state' | 'step' | 'field' | 'ordinal' | 'detail'>;

/** The stops that ended this delivery for good: the desktop released its execution, or Multica ended
 *  the task. Each says what happened in its own message. */
export function released(submission: SubmissionState) {
  return submission.detail?.code === 'delivery.released' || submission.detail?.code === 'delivery.remote_ended';
}

/** The sheet asks the user to rule out a duplicate after these stops. A released delivery explains
 *  itself instead: nothing is left that could be sent again. */
export function mayDuplicate(submission: SubmissionState) {
  return !released(submission) && submission.state === 'unknown'
    && (submission.step === 'upload' || submission.step === 'create_defect');
}

export function willCreateDefect(draft: LocalDeliveryDraftVm, defect: { ordinal: number; title: string }) {
  return lockedConclusion(draft) && !draft.created.some(fact =>
    fact.kind === 'defect' && fact.ordinal === defect.ordinal && fact.title === defect.title);
}

/** Only a draft the desktop still takes a submission for can be changed; the desktop says which
 *  ones those are, and the submission state alone does not tell (remote writes end a resubmission too). */
export function canEdit(draft: LocalDeliveryDraftVm) {
  return draft.writable && draft.resubmittable;
}

function nodeAllows(draft: LocalDeliveryDraftVm, conclusion: DraftFormState['conclusion'], note?: string) {
  if (conclusion === 'blocked') return true;
  if (conclusion === 'fail' && draft.canFail === false) return false;
  return !draft.requireOutput || !!note?.trim();
}

export function canSubmit(draft: LocalDeliveryDraftVm) {
  return canEdit(draft) && !draft.missingResult && !!draft.conclusion
    && nodeAllows(draft, draft.conclusion, draft.note) && (draft.defects.length === 0 || draft.confirmed);
}

/** A stop as the shared error display reads it; file stops share one message. */
export function stopError(detail: DeliveryStopDetail | undefined): AppErrorVm | null {
  if (!detail) return null;
  const { code, ...params } = detail;
  return { code: code.startsWith(FILE_STOP_CODE) ? 'delivery.file' : code, params };
}

/** The execution-result projection of a draft; the write commands return the same draft. */
export function deliveryOutcome(draft: LocalDeliveryDraftVm): RemoteDeliveryOutcomeVm {
  const { revision, conclusion, missingResult, confirmed, resubmittable, submission } = draft;
  return { revision, conclusion, missingResult, confirmed, resubmittable, submission };
}

export function newDefect(): DefectDraft {
  return { key: ++defectKeys, title: '', severity: 'major', foundStage: 'test' };
}

export function createFormState(draft: LocalDeliveryDraftVm): DraftFormState {
  return {
    conclusion: draft.conclusion ?? '',
    blockCategory: draft.blockCategory ?? '',
    blockIssueId: draft.blockIssueId ?? '',
    fieldValues: new Map(draft.fields.filter(field => !field.frozen)
      .map(field => [field.key, field.current === undefined ? '' : String(field.current)])),
    reason: draft.reason ?? '',
    note: draft.note ?? '',
    bugIdsText: draft.bugIds.join('\n'),
    defects: draft.defects.map(defect => ({
      key: ++defectKeys, title: defect.title, severity: defect.severity, foundStage: defect.foundStage,
      description: defect.description,
    })),
  };
}

/** The whole draft a save replaces the stored one with; null until a conclusion is chosen. */
export function buildDraftInput(draft: LocalDeliveryDraftVm, form: DraftFormState): DraftInput | null {
  const reason = form.reason.trim();
  if (form.conclusion === 'blocked') {
    return {
      conclusion: 'blocked',
      ...(form.blockCategory ? { blockCategory: form.blockCategory } : {}),
      ...(form.blockCategory === 'issue' && form.blockIssueId.trim()
        ? { blockIssueId: form.blockIssueId.trim() } : {}),
      ...(reason ? { reason } : {}),
    };
  }
  if (form.conclusion === '') return null;
  const fields = Object.fromEntries(draft.fields.flatMap((field): [string, string | number][] => {
    if (field.frozen) return field.current === undefined ? [] : [[field.key, field.current]];
    const raw = form.fieldValues.get(field.key) ?? '';
    if (!raw.trim()) return [];
    return [[field.key, field.kind === 'number' ? Number(raw.trim())
      : field.kind === 'date' || field.kind === 'link' || field.kind === 'file' ? raw.trim() : raw]];
  }));
  const note = form.note.trim();
  const base = { conclusion: form.conclusion, fields, ...(note ? { note } : {}) };
  if (form.conclusion === 'pass') return base;
  const bugIds = parseBugIds(form.bugIdsText);
  return {
    ...base,
    ...(reason ? { reason } : {}),
    ...(bugIds.length > 0 ? { bugIds } : {}),
    ...(form.defects.length > 0 ? { defects: form.defects.map((defect): DefectInput => ({
      title: defect.title.trim(), severity: defect.severity, foundStage: defect.foundStage,
      // Sent back as it was: the whole draft is replaced, so leaving it out would drop the Agent's text.
      ...(defect.description !== undefined && { description: defect.description }),
    })) } : {}),
  };
}

function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (value && typeof value === 'object') {
    const record = value as Record<string, unknown>;
    return `{${Object.keys(record).sort()
      .map(key => `${JSON.stringify(key)}:${canonical(record[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

export function evaluateDraft(draft: LocalDeliveryDraftVm, form: DraftFormState): DraftEvaluation {
  const { conclusion } = form;
  const withFields = conclusion === 'pass' || conclusion === 'fail';
  const fields = withFields
    ? draft.fields.filter(field => !field.frozen).map(field => [field, form.fieldValues.get(field.key) ?? ''] as const)
    : [];
  const bugIds = parseBugIds(form.bugIdsText);
  const bugIdsValid = bugIds.every(validUuid)
    && new Set(bugIds.map(id => id.toLowerCase())).size === bugIds.length;
  const defectsValid = form.defects.length <= MAX_DEFECTS
    && form.defects.every(defect => defect.title.trim().length > 0);
  const blockIssueValid = form.blockCategory !== 'issue' || validUuid(form.blockIssueId);
  const reasonValid = form.reason.trim().length > 0;
  const partValid = conclusion === 'fail' ? reasonValid && bugIdsValid && defectsValid
    : conclusion === 'blocked' ? form.blockCategory !== '' && blockIssueValid && reasonValid
    : conclusion === 'pass';
  const locksValid = !(lockedConclusion(draft) && conclusion !== 'fail')
    && !(lockedBlocked(draft) && conclusion === 'blocked');
  // Entered content that does not parse, as opposed to a part still missing.
  const hasFormatIssue = fields.some(([field, raw]) => raw.trim() !== '' && !fieldValueValid(field, raw))
    || (conclusion === 'fail' && ((bugIds.length > 0 && !bugIdsValid) || !defectsValid))
    || (conclusion === 'blocked' && form.blockCategory === 'issue'
      && form.blockIssueId.trim() !== '' && !blockIssueValid);
  const input = buildDraftInput(draft, form);
  return {
    valid: partValid && locksValid && nodeAllows(draft, conclusion, form.note)
      && fields.every(([field, raw]) => fieldValueValid(field, raw)),
    hasFormatIssue,
    changed: canonical(input) !== canonical(buildDraftInput(draft, createFormState(draft))),
    input,
  };
}
