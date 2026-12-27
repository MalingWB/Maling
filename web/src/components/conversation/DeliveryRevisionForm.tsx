import { useRef, useState, type ChangeEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, Loader2 } from 'lucide-react';
import { openExternalUrl } from '@/api';
import { formatSize } from '@/lib/attachment-service';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import type {
  DraftFieldVm, DraftInput, LocalDeliveryDraftVm, LocalPendingAttachmentVm, LocalPendingBlockCategory,
} from '@/types';
import {
  BLOCK_CATEGORIES, CONCLUSIONS, FOUND_STAGES, MAX_DEFECTS, SEVERITIES, createFormState, evaluateDraft,
  lockedBlocked, lockedConclusion, newDefect, type DefectDraft, type DraftFormState,
} from './deliveryRevisionModel';

/** The one scroll area and the fixed footer of the delivery sheet, in both of its layers. */
export const DELIVERY_SCROLL_CLASS = 'min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]';
export const DELIVERY_FOOTER_CLASS = 'shrink-0 space-y-2 border-t border-border/60 px-4 py-3';

const FIELD_PLACEHOLDERS = { date: 'fieldDatePlaceholder', link: 'fieldLinkPlaceholder', file: 'fieldFilePlaceholder' } as const;

/** What the page offers for a delivery file; every place that lists the attachments passes the same. */
export interface DeliveryAttachmentActions {
  /** Opens the local copy read-only in the right workspace. Absent where the page has none. */
  preview?: (attachment: LocalPendingAttachmentVm) => void;
  /** Writes the local copy to a path the user picks. */
  saveAs: (attachment: LocalPendingAttachmentVm) => Promise<void>;
}

export interface DeliveryRevisionFormProps {
  draft: LocalDeliveryDraftVm;
  busy: boolean;
  error: unknown;
  attachmentActions: DeliveryAttachmentActions;
  onSave: (input: DraftInput) => void;
  onBack: () => void;
  onClearError: () => void;
}

export function DeliveryRevisionForm({ draft, busy, error, attachmentActions, onSave, onBack, onClearError }: DeliveryRevisionFormProps) {
  const { t } = useTranslation();
  // The form draft lives here alone: a keystroke re-renders this subtree only.
  const [form, setForm] = useState<DraftFormState>(() => createFormState(draft));
  const evaluation = evaluateDraft(draft, form);
  const patch = (change: Partial<DraftFormState>) => {
    setForm(previous => ({ ...previous, ...change }));
    onClearError();
  };
  const fail = form.conclusion === 'fail';
  const blocked = form.conclusion === 'blocked';
  const text = (key: 'note' | 'reason' | 'bugIdsText') => ({
    value: form[key], disabled: busy, onChange: (event: ChangeEvent<HTMLTextAreaElement>) => patch({ [key]: event.target.value }),
  });
  return <>
    <div className={DELIVERY_SCROLL_CLASS}>
      <section className="space-y-2">
        <Label>{t('remote.pending.conclusionLabel')}</Label>
        <div role="group" aria-label={t('remote.pending.conclusionLabel')} className="flex flex-wrap gap-2">
          {CONCLUSIONS.filter(value => value !== 'fail' || draft.canFail !== false).map(value => (
            <Button key={value} type="button" size="sm" variant={form.conclusion === value ? 'default' : 'outline'}
              aria-pressed={form.conclusion === value} data-testid={`remote-delivery-conclusion-${value}`}
              disabled={busy || (lockedConclusion(draft) && value !== 'fail') || (lockedBlocked(draft) && value === 'blocked')}
              onClick={() => patch({ conclusion: value })}>
              {t(`remote.pending.conclusion.${value}`)}
            </Button>
          ))}
        </div>
        {!form.conclusion && <p className="text-xs text-muted-foreground">{t('remote.delivery.conclusionRequired')}</p>}
        {lockedConclusion(draft) && <p className="text-xs text-muted-foreground">{t('remote.delivery.lockedConclusion')}</p>}
        {lockedBlocked(draft) && <p className="text-xs text-muted-foreground">{t('remote.delivery.lockedBlocked')}</p>}
      </section>

      {!blocked && draft.fields.length > 0 && (
        <section className="space-y-3">
          <div className="space-y-1">
            <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.fieldsLabel')}</h3>
            {draft.fields.some(field => field.required && !field.frozen) && (
              <p className="text-xs text-muted-foreground">{t('remote.delivery.fieldRequired')}</p>
            )}
          </div>
          {draft.fields.map((field, index) => (
            <DraftField key={`${field.key}\u0000${index}`} field={field} disabled={busy}
              value={form.fieldValues.get(field.key) ?? ''}
              onChange={value => patch({ fieldValues: new Map(form.fieldValues).set(field.key, value) })} />
          ))}
        </section>
      )}

      <DeliveryAttachments attachments={draft.attachments} retired={draft.submission.state === 'accepted'} disabled={busy} actions={attachmentActions} />

      {!blocked && <div className="space-y-2">
        <Label htmlFor="remote-delivery-note">{t('remote.pending.noteLabel')}{draft.requireOutput && ' *'}</Label>
        <Textarea id="remote-delivery-note" data-testid="remote-delivery-note" aria-required={draft.requireOutput} className="resize-y" {...text('note')} />
      </div>}

      {fail && <>
        <div className="space-y-2">
          <Label htmlFor="remote-delivery-reason">{t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span></Label>
          <Textarea id="remote-delivery-reason" data-testid="remote-delivery-reason" aria-required="true" className="resize-y"
            placeholder={t('remote.delivery.reasonPlaceholder')} {...text('reason')} />
        </div>
        <div className="space-y-2">
          <Label htmlFor="remote-delivery-bug-ids">{t('remote.delivery.bugIdsLabel')}</Label>
          <Textarea id="remote-delivery-bug-ids" data-testid="remote-delivery-bug-ids"
            className="min-h-20 resize-y font-mono text-xs" placeholder={t('remote.delivery.bugIdsPlaceholder')}
            {...text('bugIdsText')} />
        </div>
        <section className="space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.defectsLabel')}</h3>
            <Button type="button" variant="outline" size="sm" data-testid="remote-delivery-add-defect"
              disabled={busy || form.defects.length >= MAX_DEFECTS}
              onClick={() => patch({ defects: [...form.defects, newDefect()] })}>
              {t('remote.delivery.addDefect')}
            </Button>
          </div>
          <ul className="space-y-3">
            {form.defects.map((defect, index) => (
              <DefectRow key={defect.key} defect={defect} index={index} disabled={busy}
                onChange={change => patch({ defects: form.defects.map(item => item.key === defect.key ? { ...item, ...change } : item) })}
                onRemove={() => patch({ defects: form.defects.filter(item => item.key !== defect.key) })} />
            ))}
          </ul>
        </section>
      </>}

      {blocked && <div className="space-y-4">
        <div className="space-y-2">
          <Label htmlFor="remote-delivery-category">{t('remote.delivery.categoryLabel')} <span aria-hidden="true">*</span></Label>
          <Select value={form.blockCategory} disabled={busy}
            onValueChange={value => patch({ blockCategory: value as LocalPendingBlockCategory })}>
            <SelectTrigger id="remote-delivery-category" data-testid="remote-delivery-category" aria-required="true" className="w-full min-w-0">
              <SelectValue placeholder={t('remote.delivery.chooseCategory')} />
            </SelectTrigger>
            <SelectContent>
              {BLOCK_CATEGORIES.map(value => (
                <SelectItem key={value} value={value}>{t(`remote.pending.blockCategory.${value}`)}</SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        {form.blockCategory === 'issue' && <div className="space-y-2">
          <Label htmlFor="remote-delivery-block-issue">{t('remote.delivery.blockIssueLabel')} <span aria-hidden="true">*</span></Label>
          <Input id="remote-delivery-block-issue" data-testid="remote-delivery-block-issue" aria-required="true" disabled={busy}
            value={form.blockIssueId} placeholder={t('remote.delivery.blockIssuePlaceholder')}
            onChange={event => patch({ blockIssueId: event.target.value })} />
        </div>}
        <div className="space-y-2">
          <Label htmlFor="remote-delivery-reason">{t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span></Label>
          <Textarea id="remote-delivery-reason" data-testid="remote-delivery-reason" aria-required="true" className="resize-y"
            placeholder={t('remote.delivery.reasonPlaceholder')} {...text('reason')} />
        </div>
      </div>}
    </div>
    <div className={DELIVERY_FOOTER_CLASS}>
      {error !== null && <DeliveryErrorLine error={error} />}
      {evaluation.hasFormatIssue && (
        <p role="alert" data-testid="remote-delivery-validation" className="min-w-0 text-xs text-destructive [overflow-wrap:anywhere]">
          {t('remote.delivery.invalidFormat')}
        </p>
      )}
      {evaluation.valid && !evaluation.changed && (
        <p data-testid="remote-delivery-no-changes" className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">
          {t('remote.delivery.noChanges')}
        </p>
      )}
      <div className="flex flex-wrap items-center justify-end gap-2">
        <Button type="button" variant="outline" data-testid="remote-delivery-back" disabled={busy} onClick={onBack}>
          {t('remote.delivery.back')}
        </Button>
        <Button type="button" data-testid="remote-delivery-save"
          disabled={!evaluation.valid || !evaluation.changed || busy}
          onClick={() => evaluation.input && onSave(evaluation.input)}>
          {busy && <Loader2 className="animate-spin" />}
          {busy ? t('remote.delivery.saving') : t('common.save')}
        </Button>
      </div>
    </div>
  </>;
}

export function DeliveryErrorLine({ error }: { error: unknown }) {
  const { t } = useTranslation();
  return <p role="alert" data-testid="remote-delivery-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
    {displayAppError(t, error)}
  </p>;
}

export function DeliveryAttachments({ attachments, retired, disabled, actions }: {
  attachments: LocalPendingAttachmentVm[];
  /** An accepted submission recycled the local copies: only the remote links remain. */
  retired: boolean;
  disabled: boolean;
  actions: DeliveryAttachmentActions;
}) {
  const { t } = useTranslation();
  if (attachments.length === 0) return null;
  return <section className="space-y-2">
    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.attachmentsLabel')}</h3>
    <ul className="space-y-1">
      {attachments.map((attachment, index) => (
        <DeliveryAttachmentRow key={`${attachment.field}\u0000${attachment.name}\u0000${index}`} attachment={attachment}
          retired={retired} disabled={disabled} actions={actions} />
      ))}
    </ul>
  </section>;
}

function DeliveryAttachmentRow({ attachment, retired, disabled, actions }: {
  attachment: LocalPendingAttachmentVm; retired: boolean; disabled: boolean; actions: DeliveryAttachmentActions;
}) {
  const { t } = useTranslation();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const inFlight = useRef(false);
  // Without a local copy there is nothing to open or save; a page without a right workspace only saves.
  const preview = retired ? undefined : actions.preview;
  const url = attachment.markdownUrl;
  async function saveAs() {
    if (disabled || inFlight.current) return;
    inFlight.current = true;
    setSaving(true);
    setError(null);
    try { await actions.saveAs(attachment); }
    catch (failure) { setError(failure); }
    finally { inFlight.current = false; setSaving(false); }
  }
  const testId = `remote-delivery-file-${attachment.field}`;
  return <li className="min-w-0 space-y-1">
    <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
      {/* A file no field references is known by its name alone. */}
      {!attachment.independent && <span className="min-w-0 break-words text-xs text-muted-foreground">{attachment.field}</span>}
      {preview ? <Button type="button" variant="link" data-testid={`${testId}-preview`} disabled={disabled} onClick={() => preview(attachment)}
        className="h-auto min-w-0 shrink justify-start whitespace-normal p-0 text-left font-normal [overflow-wrap:anywhere]">
        {attachment.name}
      </Button> : <span className="min-w-0 break-words">{attachment.name}</span>}
      <span className="shrink-0 text-xs tabular-nums text-muted-foreground">{formatSize(attachment.bytes)}</span>
      <span className="flex shrink-0 flex-wrap items-center gap-1">
        {!retired && <Button type="button" variant="ghost" size="xs" data-testid={`${testId}-save`} disabled={disabled || saving} onClick={() => void saveAs()}>
          {saving && <Loader2 className="animate-spin" />}
          {saving ? t('remote.delivery.savingFile') : t('remote.delivery.saveFileAs')}
        </Button>}
        {url && <Button type="button" variant="ghost" size="xs" data-testid={`${testId}-remote`} onClick={() => void openExternalUrl(url)}>
          <ExternalLink />{t('remote.delivery.viewInMultica')}
        </Button>}
      </span>
    </div>
    {error !== null && <DeliveryErrorLine error={error} />}
  </li>;
}

function DraftField({ field, value, disabled, onChange }: {
  field: DraftFieldVm;
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation();
  const id = `remote-delivery-field-${field.key}`;
  const label = (
    <Label htmlFor={field.frozen ? undefined : id} className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
      <span className="break-words">
        {field.name ?? field.key}
        {field.required && <span aria-hidden="true"> *</span>}
      </span>
      <span className="text-xs font-normal text-muted-foreground">{t(`remote.delivery.fieldKind.${field.kind}`)}</span>
    </Label>
  );
  if (field.frozen) {
    return <div data-testid={id} className="min-w-0 space-y-1">
      {label}
      <p className="whitespace-pre-wrap rounded-md border border-border/60 px-3 py-2 [overflow-wrap:anywhere]">
        {field.current === undefined ? '—' : String(field.current)}
      </p>
      <p className="text-xs text-muted-foreground">{t('remote.delivery.lockedField')}</p>
    </div>;
  }
  // An enum value the schema no longer lists stays visible as the current choice, so the user sees
  // what to change; it keeps the draft invalid until one of the listed options is picked.
  const options = field.kind === 'enum' && value && !field.options.includes(value) ? [value, ...field.options] : field.options;
  const shared = { id, 'data-testid': id, disabled, value, 'aria-required': field.required || undefined };
  const placeholder = field.kind === 'date' || field.kind === 'link' || field.kind === 'file'
    ? t(`remote.delivery.${FIELD_PLACEHOLDERS[field.kind]}`) : undefined;
  return <div className="min-w-0 space-y-2">
    {label}
    {field.kind === 'enum' ? (
      <Select value={value} disabled={disabled} onValueChange={onChange}>
        <SelectTrigger {...shared} className="w-full min-w-0">
          <SelectValue placeholder={t('remote.delivery.chooseOption')} />
        </SelectTrigger>
        <SelectContent className="w-(--radix-select-trigger-width)">
          {options.map(option => (
            <SelectItem key={option} value={option} textValue={option}>
              <span className="min-w-0 [overflow-wrap:anywhere]">{option}</span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    ) : field.kind === 'long' ? (
      <Textarea {...shared} className="resize-y" onChange={event => onChange(event.target.value)} />
    ) : (
      <Input {...shared} type={field.kind === 'number' ? 'number' : 'text'} inputMode={field.kind === 'number' ? 'decimal' : undefined}
        placeholder={placeholder} onChange={event => onChange(event.target.value)} />
    )}
  </div>;
}

function DefectRow({ defect, index, disabled, onChange, onRemove }: {
  defect: DefectDraft;
  index: number;
  disabled: boolean;
  onChange: (change: Partial<DefectDraft>) => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation();
  const id = (part: string) => `remote-delivery-defect-${part}-${defect.key}`;
  return <li className="min-w-0 space-y-2 rounded-md border border-border/60 p-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="text-xs tabular-nums text-muted-foreground">#{index + 1}</span>
      <Button type="button" variant="ghost" size="sm" data-testid={id('remove')} disabled={disabled} onClick={onRemove}>
        {t('remote.delivery.removeDefect')}
      </Button>
    </div>
    <div className="space-y-2">
      <Label htmlFor={id('title')}>{t('remote.delivery.defectTitle')}</Label>
      <Input id={id('title')} data-testid={id('title')} aria-required="true" disabled={disabled} value={defect.title}
        onChange={event => onChange({ title: event.target.value })} />
      {/* The Agent's text of the defect, shown as it is and sent back unchanged with the save. */}
      {defect.description && <p data-testid={id('description')}
        className="whitespace-pre-wrap text-xs text-muted-foreground [overflow-wrap:anywhere]">{defect.description}</p>}
    </div>
    <div className="grid gap-3 sm:grid-cols-2">
      <DefectSelect id={id('severity')} label={t('remote.delivery.defectSeverity')} value={defect.severity}
        values={SEVERITIES} message="remote.pending.defectSeverity" disabled={disabled} onChange={severity => onChange({ severity })} />
      <DefectSelect id={id('stage')} label={t('remote.delivery.defectFoundStage')} value={defect.foundStage}
        values={FOUND_STAGES} message="remote.pending.foundStage" disabled={disabled} onChange={foundStage => onChange({ foundStage })} />
    </div>
  </li>;
}

function DefectSelect<T extends string>({ id, label, value, values, message, disabled, onChange }: {
  id: string;
  label: string;
  value: T;
  values: readonly T[];
  message: string;
  disabled: boolean;
  onChange: (value: T) => void;
}) {
  const { t } = useTranslation();
  return <div className="min-w-0 space-y-2">
    <Label htmlFor={id}>{label}</Label>
    <Select value={value} disabled={disabled} onValueChange={next => onChange(next as T)}>
      <SelectTrigger id={id} data-testid={id} className="w-full min-w-0"><SelectValue /></SelectTrigger>
      <SelectContent>
        {values.map(item => <SelectItem key={item} value={item}>{t(`${message}.${item}`)}</SelectItem>)}
      </SelectContent>
    </Select>
  </div>;
}
