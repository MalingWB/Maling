import { useTranslation } from 'react-i18next';
import { formatSize } from '@/lib/attachment-service';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import type { LocalPendingBlockCategory, LocalPendingDefectSeverity, LocalPendingFoundStage } from '@/types';
import {
  BLOCK_CATEGORIES, CONCLUSIONS, FOUND_STAGES, MAX_DEFECTS, SEVERITIES,
  type AppendedDraft, type DeliveryRevisionFieldVm, type DeliveryRevisionReview,
  type RemainingDraft, type RevisionFormState,
} from './deliveryRevisionModel';

export interface DeliveryRevisionFormProps {
  testIdPrefix: string;
  messageNamespace: 'remote.revision' | 'remote.edit';
  review: DeliveryRevisionReview;
  form: RevisionFormState;
  busy: boolean;
  onUpdateForm: (patch: Partial<RevisionFormState>) => void;
  onFieldChange: (key: string, value: string) => void;
  onUpdateRemaining: (ordinal: number, patch: Partial<RemainingDraft>) => void;
  onUpdateAppended: (index: number, patch: Partial<AppendedDraft>) => void;
  onAddDefect: () => void;
  onClearError?: () => void;
}

export function DeliveryRevisionForm(props: DeliveryRevisionFormProps) {
  const {
    testIdPrefix, messageNamespace, review, form, busy,
    onUpdateForm, onFieldChange, onUpdateRemaining, onUpdateAppended, onAddDefect, onClearError,
  } = props;
  const { t } = useTranslation();
  const idPrefix = testIdPrefix;
  const messagePrefix = messageNamespace;
  const activeRemainingCount = form.remaining.filter(defect => !defect.removed).length;
  const testId = (suffix: string) => `${testIdPrefix}-${suffix}`;

  return <div className="space-y-5">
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
              data-testid={testId(`conclusion-${value}`)}
              disabled={busy || lockedByBugs || lockedByAttachments}
              onClick={() => {
                onUpdateForm({ conclusion: value });
                onClearError?.();
              }}
            >
              {t(`remote.pending.conclusion.${value}`)}
            </Button>
          );
        })}
      </div>
      {review.lockedBugIds.length > 0 && (
        <p data-testid={testId('locked-conclusion')}
          className="text-xs text-muted-foreground">{t(`${messagePrefix}.lockedConclusion`)}</p>
      )}
      {review.attachments.length > 0 && (
        <p data-testid={testId('locked-blocked')}
          className="text-xs text-muted-foreground">{t(`${messagePrefix}.lockedBlocked`)}</p>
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
            idPrefix={idPrefix}
            testIdPrefix={testIdPrefix}
            messagePrefix={messagePrefix}
            value={form.fieldValues.get(field.key) ?? ''}
            disabled={busy}
            onChange={value => onFieldChange(field.key, value)}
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
        <h3 className="text-xs font-medium text-muted-foreground">{t(`${messagePrefix}.lockedBugIdsLabel`)}</h3>
        <p className="text-xs text-muted-foreground">{t(`${messagePrefix}.lockedBugIdsHint`)}</p>
        <ul className="space-y-1">
          {review.lockedBugIds.map((bugId, index) => (
            <li key={`${bugId}\u0000${index}`} data-testid={testId(`locked-bug-${index}`)}
              className="break-all font-mono text-xs">{bugId}</li>
          ))}
        </ul>
      </section>
    )}

    {form.conclusion !== 'blocked' && (
      <div className="space-y-2">
        <Label htmlFor={testId('note')}>{t('remote.pending.noteLabel')}</Label>
        <Textarea
          id={testId('note')}
          data-testid={testId('note')}
          className="resize-y"
          disabled={busy}
          value={form.note}
          onChange={event => onUpdateForm({ note: event.target.value })}
        />
      </div>
    )}

    {form.conclusion === 'fail' && <>
      <div className="space-y-2">
        <Label htmlFor={testId('reason')}>
          {t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span>
        </Label>
        <Textarea
          id={testId('reason')}
          data-testid={testId('reason')}
          aria-required="true"
          className="resize-y"
          disabled={busy}
          value={form.reason}
          placeholder={t('remote.supplement.reasonPlaceholder')}
          onChange={event => onUpdateForm({ reason: event.target.value })}
        />
      </div>

      <div className="space-y-2">
        <Label htmlFor={testId('bug-ids')}>{t('remote.supplement.bugIdsLabel')}</Label>
        <Textarea
          id={testId('bug-ids')}
          data-testid={testId('bug-ids')}
          className="min-h-20 resize-y font-mono text-xs"
          disabled={busy}
          value={form.bugIdsText}
          placeholder={t('remote.supplement.bugIdsPlaceholder')}
          onChange={event => onUpdateForm({ bugIdsText: event.target.value })}
        />
      </div>

      <section className="space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="text-xs font-medium text-muted-foreground">{t(`${messagePrefix}.remainingDefectsLabel`)}</h3>
          <Button
            type="button"
            variant="outline"
            size="sm"
            data-testid={testId('add-defect')}
            disabled={busy || review.lockedBugIds.length + activeRemainingCount + form.appended.length >= MAX_DEFECTS}
            onClick={onAddDefect}
          >
            {t(`${messagePrefix}.addDefect`)}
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
                    data-testid={testId(`remaining-remove-${defect.ordinal}`)}
                    disabled={busy}
                    onClick={() => onUpdateRemaining(defect.ordinal, { removed: true })}
                  >
                    {t(`${messagePrefix}.removeDefect`)}
                  </Button>
                </div>
                <div className="space-y-2">
                  <Label htmlFor={testId(`remaining-title-${defect.ordinal}`)}>
                    {t('remote.supplement.defectTitle')}
                  </Label>
                  <Input
                    id={testId(`remaining-title-${defect.ordinal}`)}
                    data-testid={testId(`remaining-title-${defect.ordinal}`)}
                    aria-required="true"
                    disabled={busy}
                    value={defect.title}
                    onChange={event => onUpdateRemaining(defect.ordinal, { title: event.target.value })}
                  />
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="min-w-0 space-y-2">
                    <Label htmlFor={testId(`remaining-severity-${defect.ordinal}`)}>
                      {t('remote.supplement.defectSeverity')}
                    </Label>
                    <Select
                      value={defect.severity}
                      disabled={busy}
                      onValueChange={value => onUpdateRemaining(defect.ordinal, { severity: value as LocalPendingDefectSeverity })}
                    >
                      <SelectTrigger
                        id={testId(`remaining-severity-${defect.ordinal}`)}
                        data-testid={testId(`remaining-severity-${defect.ordinal}`)}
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
                    <Label htmlFor={testId(`remaining-stage-${defect.ordinal}`)}>
                      {t('remote.supplement.defectFoundStage')}
                    </Label>
                    <Select
                      value={defect.foundStage}
                      disabled={busy}
                      onValueChange={value => onUpdateRemaining(defect.ordinal, { foundStage: value as LocalPendingFoundStage })}
                    >
                      <SelectTrigger
                        id={testId(`remaining-stage-${defect.ordinal}`)}
                        data-testid={testId(`remaining-stage-${defect.ordinal}`)}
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
                    data-testid={testId(`appended-remove-${index}`)}
                    disabled={busy}
                    onClick={() => onUpdateForm({
                      appended: form.appended.filter((_, current) => current !== index),
                    })}
                  >
                    {t(`${messagePrefix}.removeDefect`)}
                  </Button>
                </div>
                <div className="space-y-2">
                  <Label htmlFor={testId(`appended-title-${index}`)}>
                    {t('remote.supplement.defectTitle')}
                  </Label>
                  <Input
                    id={testId(`appended-title-${index}`)}
                    data-testid={testId(`appended-title-${index}`)}
                    aria-required="true"
                    disabled={busy}
                    value={defect.title}
                    onChange={event => onUpdateAppended(index, { title: event.target.value })}
                  />
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="min-w-0 space-y-2">
                    <Label htmlFor={testId(`appended-severity-${index}`)}>
                      {t('remote.supplement.defectSeverity')}
                    </Label>
                    <Select
                      value={defect.severity}
                      disabled={busy}
                      onValueChange={value => onUpdateAppended(index, { severity: value as LocalPendingDefectSeverity })}
                    >
                      <SelectTrigger
                        id={testId(`appended-severity-${index}`)}
                        data-testid={testId(`appended-severity-${index}`)}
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
                    <Label htmlFor={testId(`appended-stage-${index}`)}>
                      {t('remote.supplement.defectFoundStage')}
                    </Label>
                    <Select
                      value={defect.foundStage}
                      disabled={busy}
                      onValueChange={value => onUpdateAppended(index, { foundStage: value as LocalPendingFoundStage })}
                    >
                      <SelectTrigger
                        id={testId(`appended-stage-${index}`)}
                        data-testid={testId(`appended-stage-${index}`)}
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
        <Label htmlFor={testId('category')}>
          {t('remote.supplement.categoryLabel')} <span aria-hidden="true">*</span>
        </Label>
        <Select
          value={form.blockCategory}
          disabled={busy}
          onValueChange={value => onUpdateForm({ blockCategory: value as LocalPendingBlockCategory })}
        >
          <SelectTrigger
            id={testId('category')}
            data-testid={testId('category')}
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
          <Label htmlFor={testId('block-issue')}>
            {t('remote.supplement.blockIssueLabel')} <span aria-hidden="true">*</span>
          </Label>
          <Input
            id={testId('block-issue')}
            data-testid={testId('block-issue')}
            aria-required="true"
            disabled={busy}
            value={form.blockIssueId}
            placeholder={t('remote.supplement.blockIssuePlaceholder')}
            onChange={event => onUpdateForm({ blockIssueId: event.target.value })}
          />
        </div>
      )}
      <div className="space-y-2">
        <Label htmlFor={testId('reason')}>
          {t('remote.pending.reasonLabel')} <span aria-hidden="true">*</span>
        </Label>
        <Textarea
          id={testId('reason')}
          data-testid={testId('reason')}
          aria-required="true"
          className="resize-y"
          disabled={busy}
          value={form.reason}
          placeholder={t('remote.supplement.reasonPlaceholder')}
          onChange={event => onUpdateForm({ reason: event.target.value })}
        />
      </div>
    </div>}
  </div>;
}

function RevisionField({ field, index, idPrefix, testIdPrefix, messagePrefix, value, disabled, onChange }: {
  field: DeliveryRevisionFieldVm;
  index: number;
  idPrefix: string;
  testIdPrefix: string;
  messagePrefix: string;
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation();
  const id = `${idPrefix}-field-${index}`;
  const testId = `${testIdPrefix}-field-${field.key}`;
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
      <p className="text-xs text-muted-foreground">{t(`${messagePrefix}.lockedField`)}</p>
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
