import { useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { recordLocalManualCheck } from '@/api';
import { Button } from '@/components/ui/button';
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from '@/components/ui/dialog';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';
import { displayAppError } from '@/i18n';
import type { RecordLocalManualCheckRequest, RemoteQueueLocator } from '@/types';
import { readFailure, type AccessLost } from './remoteTaskReads';

const MAX_NOTE_BYTES = 4096;

export interface RemotePendingManualCheckDialogProps {
  locator: RemoteQueueLocator;
  operationId: string;
  revision: number;
  onClose: () => void;
  onRecorded: () => void;
  onAccessLost?: AccessLost;
}

export function RemotePendingManualCheckDialog(props: RemotePendingManualCheckDialogProps) {
  const { locator, operationId, revision, onClose, onRecorded, onAccessLost } = props;
  const { t } = useTranslation();
  const [note, setNote] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const mountedRef = useRef(true);
  const submittingRef = useRef(false);
  const onAccessLostRef = useRef(onAccessLost);
  useLayoutEffect(() => {
    onAccessLostRef.current = onAccessLost;
  });
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const trimmedNote = note.trim();
  const noteTooLong = new TextEncoder().encode(trimmedNote).length > MAX_NOTE_BYTES;
  const close = () => {
    if (submittingRef.current) return;
    onClose();
  };

  async function submit() {
    if (!trimmedNote || noteTooLong || submittingRef.current) return;
    submittingRef.current = true;
    setSubmitting(true);
    setError(null);
    const request: RecordLocalManualCheckRequest = {
      locator,
      operationId,
      revision,
      note: trimmedNote,
    };
    try {
      await recordLocalManualCheck(request);
      if (!mountedRef.current) return;
      submittingRef.current = false;
      setSubmitting(false);
      onRecorded();
    } catch (failure) {
      if (!mountedRef.current) return;
      readFailure(failure, onAccessLostRef.current);
      if (!mountedRef.current) return;
      submittingRef.current = false;
      setSubmitting(false);
      setError(failure);
    }
  }

  return (
    <Dialog open onOpenChange={open => { if (!open) close(); }}>
      <DialogContent
        data-testid="manual-check-dialog"
        className="flex max-h-[min(40rem,calc(100dvh-2rem))] w-full max-w-lg min-w-0 flex-col gap-0 overflow-hidden p-0 sm:max-w-lg"
        onEscapeKeyDown={event => { if (submittingRef.current) event.preventDefault(); }}
        onInteractOutside={event => { if (submittingRef.current) event.preventDefault(); }}
      >
        <DialogHeader className="shrink-0 space-y-1.5 border-b border-border/60 px-6 py-4 pr-12 text-left">
          <DialogTitle className="text-base">{t('remote.manualCheck.title')}</DialogTitle>
          <DialogDescription>{t('remote.manualCheck.description')}</DialogDescription>
        </DialogHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-2 overflow-x-hidden overflow-y-auto px-6 py-4">
          <Label htmlFor="manual-check-note">{t('remote.manualCheck.noteLabel')}</Label>
          <Textarea
            id="manual-check-note"
            data-testid="manual-check-note"
            value={note}
            rows={6}
            placeholder={t('remote.manualCheck.notePlaceholder')}
            disabled={submitting}
            onChange={event => setNote(event.target.value)}
            className="min-h-28 resize-y [overflow-wrap:anywhere]"
          />
          {noteTooLong && (
            <p role="alert" data-testid="manual-check-note-limit" className="text-xs text-destructive">
              {t('remote.manualCheck.noteTooLong')}
            </p>
          )}
        </div>
        <div className="shrink-0 space-y-2 border-t border-border/60 px-6 py-3">
          {error !== null && (
            <p role="alert" data-testid="manual-check-error"
              className="min-w-0 break-words text-sm text-destructive [overflow-wrap:anywhere]">
              {displayAppError(t, error)}
            </p>
          )}
          <DialogFooter className="gap-2">
            <Button
              type="button"
              variant="outline"
              data-testid="manual-check-cancel"
              disabled={submitting}
              onClick={close}
            >
              {t('common.cancel')}
            </Button>
            <Button
              type="button"
              data-testid="manual-check-submit"
              disabled={!trimmedNote || noteTooLong || submitting}
              onClick={() => void submit()}
            >
              {submitting && <Loader2 className="animate-spin" />}
              {submitting ? t('remote.manualCheck.recording') : t('remote.manualCheck.confirm')}
            </Button>
          </DialogFooter>
        </div>
      </DialogContent>
    </Dialog>
  );
}
