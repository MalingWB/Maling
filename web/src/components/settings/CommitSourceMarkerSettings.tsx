import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { SettingsToggleRow } from './SettingsToggleRow';
import { getCommitSourceMarkerSettings, saveCommitSourceMarkerSettings } from '@/api';
import { Button } from '@/components/ui/button';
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
  return <div className="min-w-0">
    <SettingsToggleRow id="commit-source-marker" label={t('settings.commitSourceMarker.label')}
      description={t('settings.commitSourceMarker.description')} checked={enabled === true}
      disabled={enabled === null || saving} loadingLabel={saving || (enabled === null && !error) ? t('common.loading') : undefined}
      onCheckedChange={(value) => { void save(value); }} />
    {error ? <div role="alert" className="text-xs text-destructive">{displayAppError(t, error)} {enabled === null && <Button size="xs" variant="ghost" onClick={() => { setError(null); setAttempt(attempt + 1); }}>{t('common.refresh')}</Button>}</div> : null}
  </div>;
}
