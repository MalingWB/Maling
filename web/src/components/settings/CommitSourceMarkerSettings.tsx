import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle } from 'lucide-react';
import { getCommitSourceMarkerSettings, saveCommitSourceMarkerSettings } from '@/api';
import { Button } from '@/components/ui/button';
import { Switch } from '@/components/ui/switch';
import { displayAppError } from '@/i18n';

export function CommitSourceMarkerSettings() {
  const { t } = useTranslation();
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let current = true;
    void getCommitSourceMarkerSettings().then((saved) => {
      if (current) setEnabled(saved.commitSourceMarkerEnabled);
    }).catch((reason) => { if (current) setError(reason); });
    return () => { current = false; };
  }, [attempt]);

  const save = async (value: boolean) => {
    setError(null);
    setSaving(true);
    try {
      const saved = await saveCommitSourceMarkerSettings(value);
      setEnabled(saved.commitSourceMarkerEnabled);
    } catch (reason) { setError(reason); }
    finally { setSaving(false); }
  };
  return <div className="grid max-w-2xl gap-2">
    <div className="flex items-center justify-between gap-3">
      <label htmlFor="commit-source-marker" className="text-sm font-medium">{t('settings.commitSourceMarker.label')}</label>
      {saving || (enabled === null && !error) ? <LoaderCircle aria-label={t('common.loading')} className="ml-auto size-3.5 shrink-0 animate-spin" /> : null}
      <Switch id="commit-source-marker" aria-describedby="commit-source-marker-description" checked={enabled === true} disabled={enabled === null || saving} onCheckedChange={(value) => { void save(value); }} />
    </div>
    <p id="commit-source-marker-description" className="break-words text-xs text-muted-foreground">{t('settings.commitSourceMarker.description')}</p>
    {error ? <div role="alert" className="text-xs text-destructive">{displayAppError(t, error)} {enabled === null && <Button size="xs" variant="ghost" onClick={() => { setError(null); setAttempt(attempt + 1); }}>{t('common.refresh')}</Button>}</div> : null}
  </div>;
}
