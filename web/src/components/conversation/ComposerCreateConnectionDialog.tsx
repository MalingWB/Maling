import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { createServerConnection } from '@/api';
import { ConnectionDialog, actionErrorMessage } from '@/components/connections/ConnectionDialog';
import type { ServerConnectionInput, ServerConnectionVm } from '@/types';

export function ComposerCreateConnectionDialog({ connections, onSaved, onClose, restoreFocus }: {
  connections: ServerConnectionVm[]; onSaved: (row: ServerConnectionVm) => void; onClose: () => void; restoreFocus: () => void;
}) {
  const { t } = useTranslation();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const busy = useRef(false);
  const saved = useRef(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  async function submit(input: ServerConnectionInput) {
    if (busy.current) return;
    busy.current = true;
    setSaving(true); setError(null);
    try {
      const connection = await createServerConnection(input);
      if (!mounted.current) return;
      saved.current = true;
      onSaved(connection);
    } catch (cause) {
      if (mounted.current) setError(actionErrorMessage(t, cause));
    } finally {
      busy.current = false;
      if (mounted.current) setSaving(false);
    }
  }
  return <ConnectionDialog t={t} editing={null} connections={connections} saving={saving} errorMessage={error}
    onDismissError={() => setError(null)} onSave={input => void submit(input)}
    onClose={onClose} onCloseAutoFocus={event => { event.preventDefault(); if (!saved.current) restoreFocus(); }} />;
}
