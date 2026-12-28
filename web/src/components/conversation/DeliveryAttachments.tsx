import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, Loader2 } from 'lucide-react';
import { openExternalUrl } from '@/api';
import { formatSize } from '@/lib/attachment-service';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import type { LocalPendingAttachmentVm } from '@/types';

export const DELIVERY_SCROLL_CLASS = 'min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]';
export const DELIVERY_FOOTER_CLASS = 'shrink-0 space-y-2 border-t border-border/60 px-4 py-3';

export interface DeliveryAttachmentActions {
  /** Opens the local copy read-only in the right workspace. Absent where the page has none. */
  preview?: (attachment: LocalPendingAttachmentVm) => void;
  /** Writes the local copy to a path the user picks. */
  saveAs: (attachment: LocalPendingAttachmentVm) => Promise<void>;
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
