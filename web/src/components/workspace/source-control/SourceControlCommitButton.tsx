import { useLayoutEffect, useRef, useState } from 'react';
import { GitCommitHorizontal, LoaderCircle } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { previewGitCommitMessage } from '@/api';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { displayAppError } from '@/i18n';
import type { GitCommitMessagePreviewVm, GitMutationRequestVm } from '@/types';

type MarkedPreview = Extract<GitCommitMessagePreviewVm, { commitSourceMarkerEnabled: true }>;

type Preparation = { kind: 'idle' | 'loading' } | { kind: 'confirm'; preview: MarkedPreview } | { kind: 'error'; reason: unknown };
const idle: Preparation = { kind: 'idle' };

export function SourceControlCommitButton({ projectId, workspacePath, subject, body, revision, disabled, committing, onCommit }: {
  projectId: string; workspacePath: string; subject: string; body: string; revision: string; disabled: boolean; committing: boolean;
  onCommit: (input: GitMutationRequestVm) => void;
}) {
  const { t } = useTranslation();
  const [preparation, setPreparation] = useState<Preparation>(idle);
  const generation = useRef(0);
  // A pending response must not submit a previous draft, index or workspace after navigation.
  useLayoutEffect(() => {
    setPreparation(idle);
    return () => { generation.current++; };
  }, [projectId, workspacePath, subject, body, revision, disabled]);

  const submit = (confirmed?: MarkedPreview) => {
    setPreparation(idle);
    onCommit({ kind: 'commit', subject, body: body || null, expectedRevision: revision,
      ...(confirmed && { expectedMessage: confirmed.message, expectedStagedRevision: confirmed.stagedRevision }),
    });
  };
  const prepare = async () => {
    const request = ++generation.current;
    setPreparation({ kind: 'loading' });
    try {
      const preview = await previewGitCommitMessage(projectId, workspacePath, subject, body || null);
      if (generation.current !== request) return;
      if (preview.commitSourceMarkerEnabled) setPreparation({ kind: 'confirm', preview });
      else submit();
    } catch (reason) {
      if (generation.current === request) setPreparation({ kind: 'error', reason });
    }
  };
  return <div className="flex min-w-0 flex-col items-end gap-1">
    <Button size="sm" disabled={disabled || preparation.kind === 'loading' || preparation.kind === 'confirm'} onClick={() => void prepare()}>
      {committing || preparation.kind === 'loading' ? <LoaderCircle className="size-3.5 animate-spin" /> : <GitCommitHorizontal className="size-3.5" />}
      {t('sourceControl.commit')}
    </Button>
    {preparation.kind === 'error' ? <div role="alert" className="break-words text-xs text-destructive">{displayAppError(t, preparation.reason)}</div> : null}
    {preparation.kind === 'confirm' && <Dialog open onOpenChange={(open) => { if (!open) setPreparation(idle); }}>
      <DialogContent className="min-w-0 sm:max-w-xl" aria-describedby={undefined} showCloseButton={false}>
        <DialogHeader><DialogTitle>{t('sourceControl.commitMessagePreview')}</DialogTitle></DialogHeader>
        <pre className="max-h-[50vh] min-w-0 overflow-y-auto whitespace-pre-wrap break-all font-mono text-sm" data-commit-message-preview>{preparation.preview.message}</pre>
        <DialogFooter>
          <Button variant="outline" onClick={() => setPreparation(idle)}>{t('common.cancel')}</Button>
          <Button disabled={disabled} onClick={() => submit(preparation.preview)}>{t('sourceControl.commit')}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>}
  </div>;
}
