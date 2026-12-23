import type {
  LocalDeliveryEditFieldVm, LocalPendingAttachmentVm, LocalPendingBlockCategory, LocalPendingConclusion,
  LocalPendingDefectSeverity, LocalPendingDefectVm, LocalPendingFoundStage, LocalRevisionFieldVm,
  RevisionChangesInput, RevisionDefectInput, RevisionProposalEditInput,
} from '@/types';

export type DeliveryRevisionFieldVm = LocalRevisionFieldVm | LocalDeliveryEditFieldVm;

export interface DeliveryRevisionReview {
  conclusion: LocalPendingConclusion;
  blockCategory?: LocalPendingBlockCategory;
  blockIssueId?: string;
  fields: DeliveryRevisionFieldVm[];
  reason?: string;
  note?: string;
  attachments: LocalPendingAttachmentVm[];
  bugIds: string[];
  lockedBugIds: string[];
  remaining: LocalPendingDefectVm[];
}

export interface RemainingDraft {
  ordinal: number;
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
  removed: boolean;
}

export interface AppendedDraft {
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
}

export interface RevisionFormState {
  conclusion: LocalPendingConclusion;
  blockCategory: LocalPendingBlockCategory | '';
  blockIssueId: string;
  fieldValues: Map<string, string>;
  note: string;
  reason: string;
  bugIdsText: string;
  remaining: RemainingDraft[];
  appended: AppendedDraft[];
}

export interface RevisionEvaluation {
  formatValid: boolean;
  hasFormatIssue: boolean;
  valid: boolean;
  changes: RevisionChangesInput;
  changed: boolean;
}

export const MAX_DEFECTS = 20;
export const CONCLUSIONS: readonly LocalPendingConclusion[] = ['pass', 'fail', 'blocked'];
export const SEVERITIES: readonly LocalPendingDefectSeverity[] = ['blocker', 'critical', 'major', 'minor', 'trivial'];
export const FOUND_STAGES: readonly LocalPendingFoundStage[] = ['dev', 'test', 'regression', 'production'];
export const BLOCK_CATEGORIES: readonly LocalPendingBlockCategory[] = ['upstream', 'issue', 'other'];
const UUID_PATTERN = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;

export function errorCode(error: unknown): string | null {
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

export function parseBugIds(text: string): string[] {
  return text.split(/[\s,]+/).map(token => token.trim()).filter(Boolean);
}

export function validUuid(raw: string) {
  const text = raw.trim();
  return UUID_PATTERN.test(text) && !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(text);
}

export function validLink(raw: string) {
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

export function validDate(raw: string) {
  const text = raw.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(text)) {
    const time = Date.parse(`${text}T00:00:00Z`);
    return Number.isFinite(time) && new Date(time).toISOString().slice(0, 10) === text;
  }
  return /^\d{4}-\d{2}-\d{2}T/.test(text) && /(?:Z|[+-]\d{2}:\d{2})$/.test(text)
    && Number.isFinite(Date.parse(text));
}

export function fieldValueValid(field: DeliveryRevisionFieldVm, raw: string) {
  if (field.kind === 'enum') {
    if (!raw) return !field.required;
    return field.options.includes(raw);
  }
  const trimmed = raw.trim();
  if (field.kind === 'number') {
    if (!trimmed) return !field.required;
    return Number.isFinite(Number(trimmed));
  }
  if (!trimmed) return !field.required;
  if (field.kind === 'date') return validDate(raw);
  if (field.kind === 'link') return validLink(raw);
  if (field.kind === 'file') return validUuid(raw) || validLink(raw);
  return true;
}

export function bugIdsHaveProblem(parsed: string[], lockedBugIds: string[]) {
  const normalized = parsed.map(id => id.toLowerCase());
  const locked = new Set(lockedBugIds.map(id => id.toLowerCase()));
  return parsed.some(id => !validUuid(id))
    || new Set(normalized).size !== normalized.length
    || normalized.some(id => locked.has(id));
}

function arraysEqual(left: string[], right: string[]) {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}

export function createFormState(review: DeliveryRevisionReview): RevisionFormState {
  return {
    conclusion: review.conclusion,
    blockCategory: review.conclusion === 'blocked' ? (review.blockCategory ?? '') : '',
    blockIssueId: review.conclusion === 'blocked' ? (review.blockIssueId ?? '') : '',
    fieldValues: new Map(review.fields.map(field => [
      field.key,
      field.current === undefined ? '' : String(field.current),
    ])),
    note: review.note ?? '',
    reason: review.reason ?? '',
    bugIdsText: review.bugIds.join('\n'),
    remaining: review.remaining.map(defect => ({ ...defect, removed: false })),
    appended: [],
  };
}

export function buildFieldEntries(
  fields: DeliveryRevisionFieldVm[],
  values: Map<string, string>,
): [string, string | number | null][] {
  const entries: [string, string | number | null][] = [];
  for (const field of fields) {
    if (field.locked) continue;
    const raw = values.get(field.key) ?? '';
    const current = field.current;
    if (field.kind === 'enum') {
      if (raw === '') {
        if (current !== undefined && !field.required) entries.push([field.key, null]);
        continue;
      }
      if (current !== undefined && String(current) === raw) continue;
      entries.push([field.key, raw]);
      continue;
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      if (current !== undefined && !field.required) entries.push([field.key, null]);
      continue;
    }
    if (field.kind === 'number') {
      const numeric = Number(trimmed);
      if (current !== undefined && Number.isFinite(Number(current)) && Number(current) === numeric) continue;
      if (current !== undefined && String(current) === trimmed) continue;
      entries.push([field.key, numeric]);
      continue;
    }
    if (field.kind === 'date' || field.kind === 'link' || field.kind === 'file') {
      if (current !== undefined && String(current) === trimmed) continue;
      entries.push([field.key, trimmed]);
      continue;
    }
    if (current !== undefined && String(current) === raw) continue;
    entries.push([field.key, raw]);
  }
  return entries;
}

export function buildRevisionChanges(review: DeliveryRevisionReview, form: RevisionFormState) {
  const changes: RevisionChangesInput = { conclusion: form.conclusion };
  let changed = form.conclusion !== review.conclusion;

  if (form.conclusion !== 'blocked') {
    const fieldEntries = buildFieldEntries(review.fields, form.fieldValues);
    if (fieldEntries.length > 0) {
      changes.fields = Object.fromEntries(fieldEntries) as Record<string, string | number | null>;
      changed = true;
    }
  }

  if (form.conclusion === 'blocked') {
    if (form.blockCategory !== '') {
      changes.blockCategory = form.blockCategory;
      if (form.blockCategory !== review.blockCategory) changed = true;
    }
    if (form.blockCategory === 'issue') {
      const issueId = form.blockIssueId.trim();
      if (issueId) {
        changes.blockIssueId = issueId;
        if (issueId !== (review.blockIssueId ?? '')) changed = true;
      }
    }
    const reason = form.reason;
    if (reason.trim()) {
      changes.reason = reason;
      if (reason !== (review.reason ?? '')) changed = true;
    }
  } else if (form.conclusion === 'fail') {
    const reason = form.reason;
    if (reason.trim()) {
      changes.reason = reason;
      if (reason !== (review.reason ?? '')) changed = true;
    }
    const parsedBugIds = parseBugIds(form.bugIdsText);
    if (!arraysEqual(parsedBugIds, review.bugIds)) {
      changes.bugIds = parsedBugIds;
      changed = true;
    }
    const originalById = new Map(review.remaining.map(item => [item.ordinal, item]));
    const proposals: RevisionProposalEditInput[] = [];
    for (const draft of form.remaining) {
      if (draft.removed) {
        proposals.push({ ordinal: draft.ordinal, defect: null });
        continue;
      }
      const original = originalById.get(draft.ordinal);
      const title = draft.title;
      if (!original || title !== original.title || draft.severity !== original.severity
        || draft.foundStage !== original.foundStage) {
        proposals.push({
          ordinal: draft.ordinal,
          defect: { title, severity: draft.severity, foundStage: draft.foundStage },
        });
      }
    }
    if (proposals.length > 0) {
      changes.proposals = proposals;
      changed = true;
    }
    if (form.appended.length > 0) {
      changes.appendProposals = form.appended.map((defect): RevisionDefectInput => ({
        title: defect.title,
        severity: defect.severity,
        foundStage: defect.foundStage,
      }));
      changed = true;
    }
  }

  if (form.conclusion !== 'blocked') {
    const previousNote = review.note ?? '';
    if (form.note !== previousNote) {
      if (form.note.trim() === '') {
        if (previousNote) {
          changes.note = { action: 'clear' };
          changed = true;
        }
      } else {
        changes.note = { action: 'set', value: form.note };
        changed = true;
      }
    }
  }

  return { changes, changed };
}

export function evaluateRevision(review: DeliveryRevisionReview, form: RevisionFormState): RevisionEvaluation {
  const parsedBugIds = parseBugIds(form.bugIdsText);
  const bugIdsValid = !bugIdsHaveProblem(parsedBugIds, review.lockedBugIds);
  const fieldsValid = form.conclusion === 'blocked'
    || review.fields.every(field => field.locked
      || fieldValueValid(field, form.fieldValues.get(field.key) ?? ''));
  const activeDefects = [
    ...form.remaining.filter(defect => !defect.removed),
    ...form.appended,
  ];
  const defectCount = review.lockedBugIds.length + activeDefects.length;
  const defectsValid = defectCount <= MAX_DEFECTS
    && activeDefects.every(defect => defect.title.trim().length > 0);
  const blockIssueValid = form.blockCategory !== 'issue' || validUuid(form.blockIssueId);
  const lockedConclusionValid = review.lockedBugIds.length === 0 || form.conclusion === 'fail';
  const blockedAttachmentsValid = !(form.conclusion === 'blocked' && review.attachments.length > 0);
  const formatValid = fieldsValid && lockedConclusionValid && blockedAttachmentsValid && (
    form.conclusion === 'pass'
      ? true
      : form.conclusion === 'fail'
        ? form.reason.trim().length > 0 && bugIdsValid && defectsValid
        : form.blockCategory !== '' && blockIssueValid && form.reason.trim().length > 0
  );
  const fieldFormatIssue = form.conclusion !== 'blocked' && review.fields.some(field => {
    if (field.locked) return false;
    const raw = form.fieldValues.get(field.key) ?? '';
    return Boolean(raw.trim()) && !fieldValueValid(field, raw);
  });
  const hasFormatIssue = fieldFormatIssue
    || (form.conclusion === 'fail' && parsedBugIds.length > 0 && !bugIdsValid)
    || (form.conclusion === 'fail' && !defectsValid)
    || (form.conclusion === 'blocked' && form.blockCategory === 'issue'
      && Boolean(form.blockIssueId.trim()) && !blockIssueValid);
  const { changes, changed } = buildRevisionChanges(review, form);
  return { formatValid, hasFormatIssue, valid: formatValid && changed, changes, changed };
}
