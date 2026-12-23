import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { reviewLocalDeliverySupplement, saveLocalDeliverySupplement } from '@/api';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Textarea } from '@/components/ui/textarea';
import type {
  LocalDeliverySupplementReviewVm, LocalPendingBlockCategory, LocalPendingConclusion, LocalPendingDefectSeverity,
  LocalPendingFoundStage, LocalSupplementFieldSpecVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator,
  SaveLocalDeliverySupplementRequest, SupplementDeliveryInput,
} from '@/types';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface RemoteDeliverySupplementSheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  onClose: () => void;
  onStale?: () => void;
  onSaved: (delivery: RemoteDeliveryOutcomeVm) => void;
  onAccessLost?: AccessLost;
}

type SupplementState =
  | { status: 'loading' }
  | { status: 'ready'; value: LocalDeliverySupplementReviewVm }
  | { status: 'failed'; error: unknown };

interface DefectDraft {
  title: string;
  severity: LocalPendingDefectSeverity;
  foundStage: LocalPendingFoundStage;
}

const MAX_DEFECTS = 20;
const CONCLUSIONS: readonly LocalPendingConclusion[] = ['pass', 'fail', 'blocked'];
const SEVERITIES: readonly LocalPendingDefectSeverity[] = ['blocker', 'critical', 'major', 'minor', 'trivial'];
const FOUND_STAGES: readonly LocalPendingFoundStage[] = ['dev', 'test', 'regression', 'production'];
const BLOCK_CATEGORIES: readonly LocalPendingBlockCategory[] = ['upstream', 'issue', 'other'];

function errorCode(error: unknown): string | null {
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

function requiresRefresh(error: unknown) {
  return errorCode(error) === 'delivery.conflict';
}

function parseBugIds(text: string): string[] {
  return text.split(/[\s,]+/).map(token => token.trim()).filter(Boolean);
}

const UUID_PATTERN = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;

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

function fieldValueValid(field: LocalSupplementFieldSpecVm, raw: string) {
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

function buildFieldsPayload(
  fields: LocalSupplementFieldSpecVm[],
  values: Map<string, string>,
): Record<string, string | number> | undefined {
  const entries: [string, string | number][] = [];
  for (const field of fields) {
    const raw = values.get(field.key) ?? '';
    if (!raw.trim()) continue;
    if (field.kind === 'number') {
      entries.push([field.key, Number(raw.trim())]);
    } else if (field.kind === 'date' || field.kind === 'link' || field.kind === 'file') {
      entries.push([field.key, raw.trim()]);
    } else {
      entries.push([field.key, raw]);
    }
  }
  if (!entries.length) return undefined;
  return Object.fromEntries(entries);
}

export function RemoteDeliverySupplementSheet(props: RemoteDeliverySupplementSheetProps) {
  const { locator, revision, onClose, onStale, onSaved, onAccessLost } = props;
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = locator;
  const { t } = useTranslation();
  const [state, setState] = useState<SupplementState>({ status: 'loading' });
  const [conclusion, setConclusion] = useState<LocalPendingConclusion | ''>('');
  const [fieldValues, setFieldValues] = useState<Map<string, string>>(() => new Map());
  const [note, setNote] = useState('');
  const [reason, setReason] = useState('');
  const [bugIdsText, setBugIdsText] = useState('');
  const [defects, setDefects] = useState<DefectDraft[]>([]);
  const [category, setCategory] = useState<LocalPendingBlockCategory | ''>('');
  const [blockIssueId, setBlockIssueId] = useState('');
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
    setActionError(null);
    void (async () => {
      try {
        const value = await reviewLocalDeliverySupplement({
          locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
          revision,
        });
        if (!mountedRef.current || current !== sequenceRef.current) return;
        setState({ status: 'ready', value });
      } catch (error) {
        if (!mountedRef.current || current !== sequenceRef.current) return;
        readFailure(error, onAccessLostRef.current);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        if (requiresRefresh(error) && onStaleRef.current) {
          onStaleRef.current();
          return;
        }
        setState({ status: 'failed', error });
      }
    })();
  }, [workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, revision]);

  useEffect(() => { load(); }, [load]);

  const review = state.status === 'ready' ? state.value : null;
  const parsedBugIds = parseBugIds(bugIdsText);
  const bugIdsValid = parsedBugIds.every(validUuid)
    && new Set(parsedBugIds.map(id => id.toLowerCase())).size === parsedBugIds.length;
  const defectsValid = defects.every(defect => defect.title.trim().length > 0);
  const blockIssueValid = category !== 'issue' || validUuid(blockIssueId);
  const fieldsValid = conclusion === 'pass' || conclusion === 'fail'
    ? Boolean(review && review.fields.every(field => fieldValueValid(field, fieldValues.get(field.key) ?? '')))
    : true;
  const hasFormatIssue = Boolean(review && conclusion) && (
    ((conclusion === 'pass' || conclusion === 'fail')
      && (review?.fields ?? []).some(field => {
        const raw = fieldValues.get(field.key) ?? '';
        return Boolean(raw.trim()) && !fieldValueValid(field, raw);
      }))
    || (conclusion === 'fail' && ((parsedBugIds.length > 0 && !bugIdsValid) || !defectsValid))
    || (conclusion === 'blocked' && category === 'issue' && Boolean(blockIssueId.trim()) && !blockIssueValid)
  );
  const valid = Boolean(review && conclusion) && fieldsValid && (
    conclusion === 'blocked'
      ? reason.trim().length > 0 && category !== '' && (category !== 'issue' || validUuid(blockIssueId))
      : conclusion === 'fail' ? reason.trim().length > 0 && bugIdsValid && defectsValid : true
  );

  function currentDelivery(target: LocalDeliverySupplementReviewVm): SupplementDeliveryInput | null {
    if (!conclusion) return null;
    if (conclusion === 'blocked') {
      const trimmedReason = reason.trim();
      if (!trimmedReason || !category || (category === 'issue' && !validUuid(blockIssueId))) return null;
      return {
        conclusion: 'blocked',
        reason: trimmedReason,
        category,
        ...(category === 'issue' ? { blockIssueId: blockIssueId.trim() } : {}),
      };
    }
    const fields = buildFieldsPayload(target.fields, fieldValues);
    const trimmedNote = note.trim();
    if (conclusion === 'pass') {
      return {
        conclusion: 'pass',
        ...(fields ? { fields } : {}),
        ...(trimmedNote ? { note: trimmedNote } : {}),
      };
    }
    const trimmedReason = reason.trim();
    if (!trimmedReason || !bugIdsValid || !defectsValid) return null;
    const defectInputs = defects.map(defect => ({
      title: defect.title.trim(),
      severity: defect.severity,
      foundStage: defect.foundStage,
    }));
    const bugIds = parseBugIds(bugIdsText);
    return {
      conclusion: 'fail',
      ...(fields ? { fields } : {}),
      ...(trimmedNote ? { note: trimmedNote } : {}),
      reason: trimmedReason,
      ...(defectInputs.length > 0 ? { defects: defectInputs } : {}),
      ...(bugIds.length > 0 ? { bugIds } : {}),
    };
  }

  async function save() {
    if (!review || savingRef.current || !valid) return;
    const target = review;
    const delivery = currentDelivery(target);
    if (!delivery) return;
    savingRef.current = true;
    setSaving(true);
    setActionError(null);
    try {
      const request: SaveLocalDeliverySupplementRequest = {
        locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
        handle: target.handle,
        delivery,
      };
      const result = await saveLocalDeliverySupplement(request);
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
      if (requiresRefresh(error)) {
        load();
        return;
      }
      setActionError(error);
    }
  }

  function updateDefect(index: number, patch: Partial<DefectDraft>) {
    setDefects(previous => previous.map((defect, current) => current === index ? { ...defect, ...patch } : defect));
  }

  function addDefect() {
    setDefects(previous => previous.length >= MAX_DEFECTS
      ? previous
      : [...previous, { title: '', severity: 'major', foundStage: 'test' }]);
  }

  function removeDefect(index: number) {
    setDefects(previous => previous.filter((_, current) => current !== index));
  }

  const busy = saving;

  return (
    <Sheet open onOpenChange={open => { if (!open && !busy) onClose(); }}>
      <SheetContent
        data-testid="delivery-supplement-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-delivery-supplement"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.supplement.reviewTitle')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          {state.status === 'loading' && (
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />{t('remote.supplement.loading')}
            </p>
          )}
          {state.status === 'failed' && <SupplementFailure error={state.error} retry={load} />}
          {review && <div className="space-y-5">
            <section className="space-y-2">
              <Label>{t('remote.pending.conclusionLabel')}</Label>
              <div role="group" aria-label={t('remote.pending.conclusionLabel')} className="flex flex-wrap gap-2">
                {CONCLUSIONS.map(value => (
                  <Button
                    key={value}
                    type="button"
                    size="sm"
                    variant={conclusion === value ? 'default' : 'outline'}
                    aria-pressed={conclusion === value}
                    data-testid={`delivery-supplement-conclusion-${value}`}
                    disabled={busy}
                    onClick={() => { setConclusion(value); setActionError(null); }}
                  >
                    {t(`remote.pending.conclusion.${value}`)}
                  </Button>
                ))}
              </div>
              {!conclusion && (
                <p className="text-xs text-muted-foreground">{t('remote.supplement.conclusionRequired')}</p>
              )}
            </section>

            {(conclusion === 'pass' || conclusion === 'fail') && <>
              {review.fields.length > 0 && (
                <section className="space-y-3">
                  <div className="space-y-1">
                    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.fieldsLabel')}</h3>
                    {review.fields.some(field => field.required) && (
                      <p className="text-xs text-muted-foreground">{t('remote.supplement.fieldRequired')}</p>
                    )}
                  </div>
                  {review.fields.map((field, index) => (
                    <SupplementField
                      key={`${field.key}\u0000${index}`}
                      field={field}
                      index={index}
                      value={fieldValues.get(field.key) ?? ''}
                      disabled={busy}
                      onChange={value => setFieldValues(previous => new Map(previous).set(field.key, value))}
                    />
                  ))}
                </section>
              )}

              <div className="space-y-2">
                <Label htmlFor="delivery-supplement-note">{t('remote.pending.noteLabel')}</Label>
                <Textarea
                  id="delivery-supplement-note"
                  data-testid="delivery-supplement-note"
                  className="resize-y"
                  disabled={busy}
                  value={note}
                  onChange={event => setNote(event.target.value)}
                />
              </div>

              {conclusion === 'fail' && <>
                <div className="space-y-2">
                  <Label htmlFor="delivery-supplement-reason">
                    {t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span>
                  </Label>
                  <Textarea
                    id="delivery-supplement-reason"
                    data-testid="delivery-supplement-reason"
                    aria-required="true"
                    className="resize-y"
                    disabled={busy}
                    value={reason}
                    placeholder={t('remote.supplement.reasonPlaceholder')}
                    onChange={event => setReason(event.target.value)}
                  />
                </div>

                <div className="space-y-2">
                  <Label htmlFor="delivery-supplement-bug-ids">{t('remote.supplement.bugIdsLabel')}</Label>
                  <Textarea
                    id="delivery-supplement-bug-ids"
                    data-testid="delivery-supplement-bug-ids"
                    className="min-h-20 resize-y font-mono text-xs"
                    disabled={busy}
                    value={bugIdsText}
                    placeholder={t('remote.supplement.bugIdsPlaceholder')}
                    onChange={event => setBugIdsText(event.target.value)}
                  />
                </div>

                <section className="space-y-2">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.defectsLabel')}</h3>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      data-testid="delivery-supplement-add-defect"
                      disabled={busy || defects.length >= MAX_DEFECTS}
                      onClick={addDefect}
                    >
                      {t('remote.supplement.addDefect')}
                    </Button>
                  </div>
                  {defects.length > 0 && (
                    <ul className="space-y-3">
                      {defects.map((defect, index) => (
                        <li key={index} className="min-w-0 space-y-2 rounded-md border border-border/60 p-3">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <span className="text-xs tabular-nums text-muted-foreground">#{index + 1}</span>
                            <Button
                              type="button"
                              variant="ghost"
                              size="sm"
                              data-testid={`delivery-supplement-defect-remove-${index}`}
                              disabled={busy}
                              onClick={() => removeDefect(index)}
                            >
                              {t('remote.supplement.removeDefect')}
                            </Button>
                          </div>
                          <div className="space-y-2">
                            <Label htmlFor={`delivery-supplement-defect-title-${index}`}>
                              {t('remote.supplement.defectTitle')}
                            </Label>
                            <Input
                              id={`delivery-supplement-defect-title-${index}`}
                              data-testid={`delivery-supplement-defect-title-${index}`}
                              aria-required="true"
                              disabled={busy}
                              value={defect.title}
                              onChange={event => updateDefect(index, { title: event.target.value })}
                            />
                          </div>
                          <div className="grid gap-3 sm:grid-cols-2">
                            <div className="min-w-0 space-y-2">
                              <Label htmlFor={`delivery-supplement-defect-severity-${index}`}>
                                {t('remote.supplement.defectSeverity')}
                              </Label>
                              <Select
                                value={defect.severity}
                                disabled={busy}
                                onValueChange={value => updateDefect(index, { severity: value as LocalPendingDefectSeverity })}
                              >
                                <SelectTrigger
                                  id={`delivery-supplement-defect-severity-${index}`}
                                  data-testid={`delivery-supplement-defect-severity-${index}`}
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
                              <Label htmlFor={`delivery-supplement-defect-found-stage-${index}`}>
                                {t('remote.supplement.defectFoundStage')}
                              </Label>
                              <Select
                                value={defect.foundStage}
                                disabled={busy}
                                onValueChange={value => updateDefect(index, { foundStage: value as LocalPendingFoundStage })}
                              >
                                <SelectTrigger
                                  id={`delivery-supplement-defect-found-stage-${index}`}
                                  data-testid={`delivery-supplement-defect-found-stage-${index}`}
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
            </>}

            {conclusion === 'blocked' && <div className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="delivery-supplement-category">
                  {t('remote.supplement.categoryLabel')} <span aria-hidden="true">*</span>
                </Label>
                <Select
                  value={category}
                  disabled={busy}
                  onValueChange={value => setCategory(value as LocalPendingBlockCategory)}
                >
                  <SelectTrigger
                    id="delivery-supplement-category"
                    data-testid="delivery-supplement-category"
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
              {category === 'issue' && (
                <div className="space-y-2">
                  <Label htmlFor="delivery-supplement-block-issue">
                    {t('remote.supplement.blockIssueLabel')} <span aria-hidden="true">*</span>
                  </Label>
                  <Input
                    id="delivery-supplement-block-issue"
                    data-testid="delivery-supplement-block-issue"
                    aria-required="true"
                    disabled={busy}
                    value={blockIssueId}
                    placeholder={t('remote.supplement.blockIssuePlaceholder')}
                    onChange={event => setBlockIssueId(event.target.value)}
                  />
                </div>
              )}
              <div className="space-y-2">
                <Label htmlFor="delivery-supplement-reason">
                  {t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span>
                </Label>
                <Textarea
                  id="delivery-supplement-reason"
                  data-testid="delivery-supplement-reason"
                  aria-required="true"
                  className="resize-y"
                  disabled={busy}
                  value={reason}
                  placeholder={t('remote.supplement.reasonPlaceholder')}
                  onChange={event => setReason(event.target.value)}
                />
              </div>
            </div>}
          </div>}
        </div>
        {review && (
          <div className="shrink-0 space-y-2 border-t border-border/60 px-4 py-3">
            {actionError !== null && (
              <p role="alert" data-testid="delivery-supplement-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
                {displayAppError(t, actionError)}
              </p>
            )}
            {hasFormatIssue && (
              <p role="alert" data-testid="delivery-supplement-validation" className="min-w-0 text-xs text-destructive [overflow-wrap:anywhere]">
                {t('remote.supplement.invalidFormat')}
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button
                type="button"
                data-testid="delivery-supplement-save"
                disabled={!valid || saving}
                onClick={() => void save()}
              >
                {saving && <Loader2 className="animate-spin" />}
                {saving ? t('remote.supplement.saving') : t('remote.supplement.save')}
              </Button>
            </div>
          </div>
        )}
      </SheetContent>
    </Sheet>
  );
}

function SupplementFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {t('remote.supplement.reviewFailed')} {displayAppError(t, error)}
    </p>
    <Button type="button" variant="outline" size="sm" data-testid="delivery-supplement-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}

function SupplementField({ field, index, value, disabled, onChange }: {
  field: LocalSupplementFieldSpecVm;
  index: number;
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation();
  const id = `delivery-supplement-field-${index}`;
  const testId = `delivery-supplement-field-${field.key}`;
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
          {field.options.map(option => (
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
