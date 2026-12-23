import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { reviewLocalDeliveryRevision, saveLocalDeliveryRevision } from '@/api';
import { displayAppError } from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Textarea } from '@/components/ui/textarea';
import type {
  LocalDeliveryRevisionRequest, LocalDeliveryRevisionVm, LocalPendingBlockCategory, LocalPendingConclusion,
  LocalPendingDefectSeverity, LocalPendingFoundStage, LocalRevisionFieldVm, RemoteDeliveryOutcomeVm,
  RemoteQueueLocator, RevisionChangesInput, RevisionProposalEditInput, SaveLocalDeliveryRevisionRequest,
} from '@/types';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface RemoteDeliveryRevisionSheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  operationId: string;
  onClose: () => void;
  onStale?: () => void;
  onSaved: (delivery: RemoteDeliveryOutcomeVm) => void;
  onAccessLost?: AccessLost;
}

type RevisionState =
  | { status: 'loading' }
  | { status: 'ready'; value: LocalDeliveryRevisionVm }
  | { status: 'failed'; error: unknown };

interface RemainingDraft {
  ordinal: number;
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
  removed: boolean;
}

interface AppendedDraft {
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
}

interface RevisionFormState {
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

const MAX_DEFECTS = 20;
const CONCLUSIONS: readonly LocalPendingConclusion[] = ['pass', 'fail', 'blocked'];
const SEVERITIES: readonly LocalPendingDefectSeverity[] = ['blocker', 'critical', 'major', 'minor', 'trivial'];
const FOUND_STAGES: readonly LocalPendingFoundStage[] = ['dev', 'test', 'regression', 'production'];
const BLOCK_CATEGORIES: readonly LocalPendingBlockCategory[] = ['upstream', 'issue', 'other'];
const UUID_PATTERN = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;

function errorCode(error: unknown): string | null {
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

function parseBugIds(text: string): string[] {
  return text.split(/[\s,]+/).map(token => token.trim()).filter(Boolean);
}

function validUuid(raw: string) {
  const text = raw.trim();
  return UUID_PATTERN.test(text) && !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(text);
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

function fieldValueValid(field: LocalRevisionFieldVm, raw: string) {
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

function bugIdsHaveProblem(parsed: string[], lockedBugIds: string[]) {
  const normalized = parsed.map(id => id.toLowerCase());
  const locked = new Set(lockedBugIds.map(id => id.toLowerCase()));
  return parsed.some(id => !validUuid(id))
    || new Set(normalized).size !== normalized.length
    || normalized.some(id => locked.has(id));
}

function arraysEqual(left: string[], right: string[]) {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}

function createFormState(review: LocalDeliveryRevisionVm): RevisionFormState {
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

function buildFieldEntries(
  fields: LocalRevisionFieldVm[],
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

function buildRevisionChanges(review: LocalDeliveryRevisionVm, form: RevisionFormState) {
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
      changes.appendProposals = form.appended.map(defect => ({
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

interface RevisionEvaluation {
  formatValid: boolean;
  hasFormatIssue: boolean;
  valid: boolean;
  changes: RevisionChangesInput;
  changed: boolean;
}

function evaluateRevision(review: LocalDeliveryRevisionVm, form: RevisionFormState): RevisionEvaluation {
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

export function RemoteDeliveryRevisionSheet(props: RemoteDeliveryRevisionSheetProps) {
  const { locator, revision, operationId, onClose, onStale, onSaved, onAccessLost } = props;
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = locator;
  const { t } = useTranslation();
  const [state, setState] = useState<RevisionState>({ status: 'loading' });
  const [form, setForm] = useState<RevisionFormState | null>(null);
  const [saving, setSaving] = useState(false);
  const [actionError, setActionError] = useState<unknown>(null);
  const sequenceRef = useRef(0);
  const mountedRef = useRef(true);
  const savingRef = useRef(false);
  const onAccessLostRef = useRef(onAccessLost);
  const onStaleRef = useRef(onStale);
  useLayoutEffect(() => {
    onAccessLostRef.current = onAccessLost;
    onStaleRef.current = onStale;
  });
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      sequenceRef.current += 1;
    };
  }, []);

  const load = useCallback(() => {
    const current = ++sequenceRef.current;
    setState({ status: 'loading' });
    setForm(null);
    setActionError(null);
    void (async () => {
      try {
        const request: LocalDeliveryRevisionRequest = {
          locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
          revision,
          operationId,
        };
        const value = await reviewLocalDeliveryRevision(request);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        setState({ status: 'ready', value });
        setForm(createFormState(value));
      } catch (error) {
        if (!mountedRef.current || current !== sequenceRef.current) return;
        readFailure(error, onAccessLostRef.current);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        if (errorCode(error) === 'delivery.conflict' && onStaleRef.current) {
          onStaleRef.current();
          return;
        }
        setState({ status: 'failed', error });
      }
    })();
  }, [workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, revision, operationId]);

  useEffect(() => { load(); }, [load]);

  const review = state.status === 'ready' ? state.value : null;
  const evaluation = review && form ? evaluateRevision(review, form) : null;
  const busy = saving;

  function updateForm(patch: Partial<RevisionFormState>) {
    setForm(previous => previous ? { ...previous, ...patch } : previous);
  }

  function updateRemaining(ordinal: number, patch: Partial<RemainingDraft>) {
    setForm(previous => previous ? {
      ...previous,
      remaining: previous.remaining.map(defect => defect.ordinal === ordinal ? { ...defect, ...patch } : defect),
    } : previous);
  }

  function updateAppended(index: number, patch: Partial<AppendedDraft>) {
    setForm(previous => previous ? {
      ...previous,
      appended: previous.appended.map((defect, current) => current === index ? { ...defect, ...patch } : defect),
    } : previous);
  }

  function addDefect() {
    setForm(previous => {
      if (!previous) return previous;
      const activeCount = (review?.lockedBugIds.length ?? 0)
        + previous.remaining.filter(defect => !defect.removed).length + previous.appended.length;
      if (activeCount >= MAX_DEFECTS) return previous;
      return { ...previous, appended: [...previous.appended, { title: '', severity: 'major', foundStage: 'test' }] };
    });
  }

  async function save() {
    if (!review || !form || !evaluation || savingRef.current || !evaluation.valid) return;
    const target = review;
    const { changes } = buildRevisionChanges(target, form);
    savingRef.current = true;
    setSaving(true);
    setActionError(null);
    try {
      const request: SaveLocalDeliveryRevisionRequest = {
        locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
        handle: target.handle,
        changes,
      };
      const result = await saveLocalDeliveryRevision(request);
      savingRef.current = false;
      if (!mountedRef.current) return;
      setSaving(false);
      onSaved(result.delivery);
      onClose();
    } catch (error) {
      savingRef.current = false;
      if (!mountedRef.current) return;
      setSaving(false);
      readFailure(error, onAccessLostRef.current);
      if (!mountedRef.current) return;
      if (errorCode(error) === 'delivery.conflict') {
        load();
        return;
      }
      setActionError(error);
    }
  }

  const activeRemainingCount = form ? form.remaining.filter(defect => !defect.removed).length : 0;

  return (
    <Sheet open onOpenChange={open => { if (!open && !busy) onClose(); }}>
      <SheetContent
        data-testid="delivery-revision-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-delivery-revision"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.revision.reviewTitle')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          {state.status === 'loading' && (
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />{t('remote.revision.loading')}
            </p>
          )}
          {state.status === 'failed' && <RevisionFailure error={state.error} retry={load} />}
          {review && form && evaluation && <div className="space-y-5">
            <section className="space-y-2">
              <Label>{t('remote.pending.conclusionLabel')}</Label>
              <div role="group" aria-label={t('remote.pending.conclusionLabel')} className="flex flex-wrap gap-2">
                {CONCLUSIONS.map(value => {
                  const lockedByBugs = review.lockedBugIds.length > 0 && value !== 'fail';
                  const lockedByAttachments = review.attachments.length > 0 && value === 'blocked';
                  return (
                    <Button
                      key={value}
                      type="button"
                      size="sm"
                      variant={form.conclusion === value ? 'default' : 'outline'}
                      aria-pressed={form.conclusion === value}
                      data-testid={`delivery-revision-conclusion-${value}`}
                      disabled={busy || lockedByBugs || lockedByAttachments}
                      onClick={() => {
                        updateForm({ conclusion: value });
                        setActionError(null);
                      }}
                    >
                      {t(`remote.pending.conclusion.${value}`)}
                    </Button>
                  );
                })}
              </div>
              {review.lockedBugIds.length > 0 && (
                <p data-testid="delivery-revision-locked-conclusion"
                  className="text-xs text-muted-foreground">{t('remote.revision.lockedConclusion')}</p>
              )}
              {review.attachments.length > 0 && (
                <p data-testid="delivery-revision-locked-blocked"
                  className="text-xs text-muted-foreground">{t('remote.revision.lockedBlocked')}</p>
              )}
            </section>

            {form.conclusion !== 'blocked' && review.fields.length > 0 && (
              <section className="space-y-3">
                <div className="space-y-1">
                  <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.fieldsLabel')}</h3>
                  {review.fields.some(field => field.required && !field.locked) && (
                    <p className="text-xs text-muted-foreground">{t('remote.supplement.fieldRequired')}</p>
                  )}
                </div>
                {review.fields.map((field, index) => (
                  <RevisionField
                    key={`${field.key}\u0000${index}`}
                    field={field}
                    index={index}
                    value={form.fieldValues.get(field.key) ?? ''}
                    disabled={busy}
                    onChange={value => setForm(previous => previous
                      ? { ...previous, fieldValues: new Map(previous.fieldValues).set(field.key, value) }
                      : previous)}
                  />
                ))}
              </section>
            )}

            {review.attachments.length > 0 && (
              <section className="space-y-2">
                <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.attachmentsLabel')}</h3>
                <ul className="space-y-1">
                  {review.attachments.map((attachment, index) => (
                    <li key={`${attachment.field}\u0000${attachment.name}\u0000${index}`}
                      className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
                      <span className="min-w-0 break-words text-xs text-muted-foreground">{attachment.field}</span>
                      <span className="min-w-0 break-words">{attachment.name}</span>
                      <span className="shrink-0 text-xs tabular-nums text-muted-foreground">{formatSize(attachment.bytes)}</span>
                    </li>
                  ))}
                </ul>
              </section>
            )}

            {review.lockedBugIds.length > 0 && (
              <section className="space-y-2">
                <h3 className="text-xs font-medium text-muted-foreground">{t('remote.revision.lockedBugIdsLabel')}</h3>
                <p className="text-xs text-muted-foreground">{t('remote.revision.lockedBugIdsHint')}</p>
                <ul className="space-y-1">
                  {review.lockedBugIds.map((bugId, index) => (
                    <li key={`${bugId}\u0000${index}`} data-testid={`delivery-revision-locked-bug-${index}`}
                      className="break-all font-mono text-xs">{bugId}</li>
                  ))}
                </ul>
              </section>
            )}

            {form.conclusion !== 'blocked' && (
              <div className="space-y-2">
                <Label htmlFor="delivery-revision-note">{t('remote.pending.noteLabel')}</Label>
                <Textarea
                  id="delivery-revision-note"
                  data-testid="delivery-revision-note"
                  className="resize-y"
                  disabled={busy}
                  value={form.note}
                  onChange={event => updateForm({ note: event.target.value })}
                />
              </div>
            )}

            {form.conclusion === 'fail' && <>
              <div className="space-y-2">
                <Label htmlFor="delivery-revision-reason">
                  {t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span>
                </Label>
                <Textarea
                  id="delivery-revision-reason"
                  data-testid="delivery-revision-reason"
                  aria-required="true"
                  className="resize-y"
                  disabled={busy}
                  value={form.reason}
                  placeholder={t('remote.supplement.reasonPlaceholder')}
                  onChange={event => updateForm({ reason: event.target.value })}
                />
              </div>

              <div className="space-y-2">
                <Label htmlFor="delivery-revision-bug-ids">{t('remote.supplement.bugIdsLabel')}</Label>
                <Textarea
                  id="delivery-revision-bug-ids"
                  data-testid="delivery-revision-bug-ids"
                  className="min-h-20 resize-y font-mono text-xs"
                  disabled={busy}
                  value={form.bugIdsText}
                  placeholder={t('remote.supplement.bugIdsPlaceholder')}
                  onChange={event => updateForm({ bugIdsText: event.target.value })}
                />
              </div>

              <section className="space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h3 className="text-xs font-medium text-muted-foreground">{t('remote.revision.remainingDefectsLabel')}</h3>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    data-testid="delivery-revision-add-defect"
                    disabled={busy || review.lockedBugIds.length + activeRemainingCount + form.appended.length >= MAX_DEFECTS}
                    onClick={addDefect}
                  >
                    {t('remote.revision.addDefect')}
                  </Button>
                </div>
                {form.remaining.some(defect => !defect.removed) && (
                  <ul className="space-y-3">
                    {form.remaining.filter(defect => !defect.removed).map(defect => (
                      <li key={`remaining-${defect.ordinal}`} className="min-w-0 space-y-2 rounded-md border border-border/60 p-3">
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <span className="text-xs tabular-nums text-muted-foreground">#{defect.ordinal + 1}</span>
                          <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            data-testid={`delivery-revision-remaining-remove-${defect.ordinal}`}
                            disabled={busy}
                            onClick={() => updateRemaining(defect.ordinal, { removed: true })}
                          >
                            {t('remote.revision.removeDefect')}
                          </Button>
                        </div>
                        <div className="space-y-2">
                          <Label htmlFor={`delivery-revision-remaining-title-${defect.ordinal}`}>
                            {t('remote.supplement.defectTitle')}
                          </Label>
                          <Input
                            id={`delivery-revision-remaining-title-${defect.ordinal}`}
                            data-testid={`delivery-revision-remaining-title-${defect.ordinal}`}
                            aria-required="true"
                            disabled={busy}
                            value={defect.title}
                            onChange={event => updateRemaining(defect.ordinal, { title: event.target.value })}
                          />
                        </div>
                        <div className="grid gap-3 sm:grid-cols-2">
                          <div className="min-w-0 space-y-2">
                            <Label htmlFor={`delivery-revision-remaining-severity-${defect.ordinal}`}>
                              {t('remote.supplement.defectSeverity')}
                            </Label>
                            <Select
                              value={defect.severity}
                              disabled={busy}
                              onValueChange={value => updateRemaining(defect.ordinal, { severity: value as LocalPendingDefectSeverity })}
                            >
                              <SelectTrigger
                                id={`delivery-revision-remaining-severity-${defect.ordinal}`}
                                data-testid={`delivery-revision-remaining-severity-${defect.ordinal}`}
                                className="w-full min-w-0"
                              >
                                <SelectValue />
                              </SelectTrigger>
                              <SelectContent>
                                {SEVERITIES.map(value => (
                                  <SelectItem key={value} value={value}>
                                    {t(`remote.pending.defectSeverity.${value}`)}
                                  </SelectItem>
                                ))}
                              </SelectContent>
                            </Select>
                          </div>
                          <div className="min-w-0 space-y-2">
                            <Label htmlFor={`delivery-revision-remaining-stage-${defect.ordinal}`}>
                              {t('remote.supplement.defectFoundStage')}
                            </Label>
                            <Select
                              value={defect.foundStage}
                              disabled={busy}
                              onValueChange={value => updateRemaining(defect.ordinal, { foundStage: value as LocalPendingFoundStage })}
                            >
                              <SelectTrigger
                                id={`delivery-revision-remaining-stage-${defect.ordinal}`}
                                data-testid={`delivery-revision-remaining-stage-${defect.ordinal}`}
                                className="w-full min-w-0"
                              >
                                <SelectValue />
                              </SelectTrigger>
                              <SelectContent>
                                {FOUND_STAGES.map(value => (
                                  <SelectItem key={value} value={value}>
                                    {t(`remote.pending.foundStage.${value}`)}
                                  </SelectItem>
                                ))}
                              </SelectContent>
                            </Select>
                          </div>
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
                {form.appended.length > 0 && (
                  <ul className="space-y-3">
                    {form.appended.map((defect, index) => (
                      <li key={`appended-${index}`} className="min-w-0 space-y-2 rounded-md border border-border/60 p-3">
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <span className="text-xs tabular-nums text-muted-foreground">
                            #{review.remaining.length + index + 1}
                          </span>
                          <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            data-testid={`delivery-revision-appended-remove-${index}`}
                            disabled={busy}
                            onClick={() => updateForm({
                              appended: form.appended.filter((_, current) => current !== index),
                            })}
                          >
                            {t('remote.revision.removeDefect')}
                          </Button>
                        </div>
                        <div className="space-y-2">
                          <Label htmlFor={`delivery-revision-appended-title-${index}`}>
                            {t('remote.supplement.defectTitle')}
                          </Label>
                          <Input
                            id={`delivery-revision-appended-title-${index}`}
                            data-testid={`delivery-revision-appended-title-${index}`}
                            aria-required="true"
                            disabled={busy}
                            value={defect.title}
                            onChange={event => updateAppended(index, { title: event.target.value })}
                          />
                        </div>
                        <div className="grid gap-3 sm:grid-cols-2">
                          <div className="min-w-0 space-y-2">
                            <Label htmlFor={`delivery-revision-appended-severity-${index}`}>
                              {t('remote.supplement.defectSeverity')}
                            </Label>
                            <Select
                              value={defect.severity}
                              disabled={busy}
                              onValueChange={value => updateAppended(index, { severity: value as LocalPendingDefectSeverity })}
                            >
                              <SelectTrigger
                                id={`delivery-revision-appended-severity-${index}`}
                                data-testid={`delivery-revision-appended-severity-${index}`}
                                className="w-full min-w-0"
                              >
                                <SelectValue />
                              </SelectTrigger>
                              <SelectContent>
                                {SEVERITIES.map(value => (
                                  <SelectItem key={value} value={value}>
                                    {t(`remote.pending.defectSeverity.${value}`)}
                                  </SelectItem>
                                ))}
                              </SelectContent>
                            </Select>
                          </div>
                          <div className="min-w-0 space-y-2">
                            <Label htmlFor={`delivery-revision-appended-stage-${index}`}>
                              {t('remote.supplement.defectFoundStage')}
                            </Label>
                            <Select
                              value={defect.foundStage}
                              disabled={busy}
                              onValueChange={value => updateAppended(index, { foundStage: value as LocalPendingFoundStage })}
                            >
                              <SelectTrigger
                                id={`delivery-revision-appended-stage-${index}`}
                                data-testid={`delivery-revision-appended-stage-${index}`}
                                className="w-full min-w-0"
                              >
                                <SelectValue />
                              </SelectTrigger>
                              <SelectContent>
                                {FOUND_STAGES.map(value => (
                                  <SelectItem key={value} value={value}>
                                    {t(`remote.pending.foundStage.${value}`)}
                                  </SelectItem>
                                ))}
                              </SelectContent>
                            </Select>
                          </div>
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
              </section>
            </>}

            {form.conclusion === 'blocked' && <div className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="delivery-revision-category">
                  {t('remote.supplement.categoryLabel')} <span aria-hidden="true">*</span>
                </Label>
                <Select
                  value={form.blockCategory}
                  disabled={busy}
                  onValueChange={value => updateForm({ blockCategory: value as LocalPendingBlockCategory })}
                >
                  <SelectTrigger
                    id="delivery-revision-category"
                    data-testid="delivery-revision-category"
                    aria-required="true"
                    className="w-full min-w-0"
                  >
                    <SelectValue placeholder={t('remote.supplement.chooseCategory')} />
                  </SelectTrigger>
                  <SelectContent>
                    {BLOCK_CATEGORIES.map(value => (
                      <SelectItem key={value} value={value}>
                        {t(`remote.pending.blockCategory.${value}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
              {form.blockCategory === 'issue' && (
                <div className="space-y-2">
                  <Label htmlFor="delivery-revision-block-issue">
                    {t('remote.supplement.blockIssueLabel')} <span aria-hidden="true">*</span>
                  </Label>
                  <Input
                    id="delivery-revision-block-issue"
                    data-testid="delivery-revision-block-issue"
                    aria-required="true"
                    disabled={busy}
                    value={form.blockIssueId}
                    placeholder={t('remote.supplement.blockIssuePlaceholder')}
                    onChange={event => updateForm({ blockIssueId: event.target.value })}
                  />
                </div>
              )}
              <div className="space-y-2">
                <Label htmlFor="delivery-revision-reason">
                  {t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span>
                </Label>
                <Textarea
                  id="delivery-revision-reason"
                  data-testid="delivery-revision-reason"
                  aria-required="true"
                  className="resize-y"
                  disabled={busy}
                  value={form.reason}
                  placeholder={t('remote.supplement.reasonPlaceholder')}
                  onChange={event => updateForm({ reason: event.target.value })}
                />
              </div>
            </div>}
          </div>}
        </div>
        {review && form && evaluation && (
          <div className="shrink-0 space-y-2 border-t border-border/60 px-4 py-3">
            {actionError !== null && (
              <p role="alert" data-testid="delivery-revision-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
                {displayAppError(t, actionError)}
              </p>
            )}
            {evaluation.hasFormatIssue && (
              <p role="alert" data-testid="delivery-revision-validation" className="min-w-0 text-xs text-destructive [overflow-wrap:anywhere]">
                {t('remote.revision.invalidFormat')}
              </p>
            )}
            {evaluation.formatValid && !evaluation.changed && (
              <p data-testid="delivery-revision-no-changes" className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                {t('remote.revision.noChanges')}
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button
                type="button"
                data-testid="delivery-revision-save"
                disabled={!evaluation.valid || saving}
                onClick={() => void save()}
              >
                {saving && <Loader2 className="animate-spin" />}
                {saving ? t('remote.revision.saving') : t('remote.revision.save')}
              </Button>
            </div>
          </div>
        )}
      </SheetContent>
    </Sheet>
  );
}

function RevisionFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {t('remote.revision.reviewFailed')} {displayAppError(t, error)}
    </p>
    <Button type="button" variant="outline" size="sm" data-testid="delivery-revision-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}

function RevisionField({ field, index, value, disabled, onChange }: {
  field: LocalRevisionFieldVm;
  index: number;
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation();
  const id = `delivery-revision-field-${index}`;
  const testId = `delivery-revision-field-${field.key}`;
  if (field.locked) {
    const current = field.current === undefined ? '—' : String(field.current);
    return <div data-testid={testId} className="min-w-0 space-y-1">
      <Label className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
        <span className="break-words">{field.name ?? field.key}</span>
        <span className="text-xs font-normal text-muted-foreground">
          {t(`remote.supplement.fieldKind.${field.kind}`)}
        </span>
      </Label>
      <p className="whitespace-pre-wrap rounded-md border border-border/60 px-3 py-2 [overflow-wrap:anywhere]">{current}</p>
      <p className="text-xs text-muted-foreground">{t('remote.revision.lockedField')}</p>
    </div>;
  }
  const optionValues = field.kind === 'enum' && value && !field.options.includes(value)
    ? [value, ...field.options]
    : field.options;
  return <div className="min-w-0 space-y-2">
    <Label htmlFor={id} className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
      <span className="break-words">
        {field.name ?? field.key}
        {field.required && <span aria-hidden="true"> *</span>}
      </span>
      <span className="text-xs font-normal text-muted-foreground">
        {t(`remote.supplement.fieldKind.${field.kind}`)}
      </span>
    </Label>
    {field.kind === 'enum' ? (
      <Select value={value} disabled={disabled} onValueChange={onChange}>
        <SelectTrigger id={id} data-testid={testId} aria-required={field.required || undefined} className="w-full min-w-0">
          <SelectValue placeholder={t('remote.supplement.chooseOption')} />
        </SelectTrigger>
        <SelectContent className="w-(--radix-select-trigger-width)">
          {optionValues.map(option => (
            <SelectItem key={option} value={option} textValue={option}>
              <span className="min-w-0 [overflow-wrap:anywhere]">{option}</span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    ) : field.kind === 'long' ? (
      <Textarea
        id={id}
        data-testid={testId}
        aria-required={field.required || undefined}
        className="resize-y"
        disabled={disabled}
        value={value}
        onChange={event => onChange(event.target.value)}
      />
    ) : field.kind === 'number' ? (
      <Input
        id={id}
        data-testid={testId}
        aria-required={field.required || undefined}
        type="number"
        inputMode="decimal"
        disabled={disabled}
        value={value}
        onChange={event => onChange(event.target.value)}
      />
    ) : field.kind === 'date' ? (
      <Input
        id={id}
        data-testid={testId}
        aria-required={field.required || undefined}
        disabled={disabled}
        value={value}
        placeholder={t('remote.supplement.fieldDatePlaceholder')}
        onChange={event => onChange(event.target.value)}
      />
    ) : field.kind === 'link' ? (
      <Input
        id={id}
        data-testid={testId}
        aria-required={field.required || undefined}
        disabled={disabled}
        value={value}
        placeholder={t('remote.supplement.fieldLinkPlaceholder')}
        onChange={event => onChange(event.target.value)}
      />
    ) : field.kind === 'file' ? (
      <Input
        id={id}
        data-testid={testId}
        aria-required={field.required || undefined}
        disabled={disabled}
        value={value}
        placeholder={t('remote.supplement.fieldFilePlaceholder')}
        onChange={event => onChange(event.target.value)}
      />
    ) : (
      <Input
        id={id}
        data-testid={testId}
        aria-required={field.required || undefined}
        disabled={disabled}
        value={value}
        onChange={event => onChange(event.target.value)}
      />
    )}
  </div>;
}
