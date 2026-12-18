import { useMemo, useState } from 'react';
import type { TFunction } from 'i18next';
import { Loader2, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Checkbox } from '@/components/ui/checkbox';
import type { AppErrorVm, ConnectionAuthMethod, ConnectionEnvironment, ServerConnectionInput, ServerConnectionVm } from '@/types';


function isAppErrorVm(value: unknown): value is AppErrorVm {
  return Boolean(value)
    && typeof value === 'object'
    && typeof (value as Partial<AppErrorVm>).code === 'string'
    && typeof (value as Partial<AppErrorVm>).params === 'object'
    && (value as Partial<AppErrorVm>).params !== null;
}

/** Structured backend errors carry only a code + params, never user copy — the
 *  frontend owns the message via `errors.<code>` (dots become nested i18n keys). */
export function actionErrorMessage(t: TFunction, error: unknown): string {
  if (isAppErrorVm(error)) return t(`errors.${error.code}`, error.params as Record<string, unknown>);
  return t('connections.management.actionFailed');
}

const NO_JUMP_VALUE = 'none';

export function ConnectionDialog({
  t,
  editing,
  connections,
  saving,
  errorMessage,
  onDismissError,
  onSave,
  onClose,
  onCloseAutoFocus,
}: {
  t: TFunction;
  editing: ServerConnectionVm | null;
  connections: ServerConnectionVm[];
  saving: boolean;
  errorMessage: string | null;
  onDismissError: () => void;
  onSave: (input: ServerConnectionInput) => void;
  onClose: () => void;
  onCloseAutoFocus?: (event: Event) => void;
}) {
  const [name, setName] = useState(editing?.name ?? '');
  const [host, setHost] = useState(editing?.host ?? '');
  const [port, setPort] = useState(String(editing?.port ?? 22));
  const [username, setUsername] = useState(editing?.username ?? '');
  const [authMethod, setAuthMethod] = useState<ConnectionAuthMethod>(editing?.authMethod ?? 'password');
  const [keyPath, setKeyPath] = useState<string>(editing?.keyPath ?? '');
  const [jumpRef, setJumpRef] = useState<string>(editing?.jumpRef ?? '');
  const [env, setEnv] = useState<ConnectionEnvironment>(editing?.env ?? 'test');
  const [secret, setSecret] = useState('');
  const [saveSecret, setSaveSecret] = useState(false);
  const [clearSecret, setClearSecret] = useState(false);

  const jumpOptions = useMemo(() => {
    const options = connections.filter((connection) => connection.id !== editing?.id);
    if (editing?.jumpRef && editing.jumpMissing && !options.some((option) => option.id === editing.jumpRef)) {
      return [{ id: editing.jumpRef, name: t('connections.management.jumpMissing') }, ...options];
    }
    return options;
  }, [connections, editing, t]);

  const portNumber = Number(port);
  const validated =
    name.trim().length > 0 &&
    host.trim().length > 0 &&
    username.trim().length > 0 &&
    Number.isInteger(portNumber) &&
    portNumber > 0 && portNumber <= 65535 &&
    (authMethod === 'password' || keyPath.trim().length > 0);

  const submit = () => {
    if (!validated || saving) return;
    onSave({
      name: name.trim(),
      host: host.trim(),
      port: portNumber,
      username: username.trim(),
      authMethod,
      keyPath: authMethod === 'publicKey' ? keyPath.trim() : null,
      jumpRef: jumpRef && jumpRef !== NO_JUMP_VALUE ? jumpRef : null,
      env,
      secret: saveSecret && secret ? secret : null,
      clearSecret: Boolean(editing) && clearSecret,
    });
  };

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !saving) onClose(); }}>
      <DialogContent className="flex max-h-[90dvh] flex-col overflow-hidden sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <DialogHeader className="shrink-0">
          <DialogTitle>{editing ? t('connections.dialog.editTitle') : t('connections.dialog.createTitle')}</DialogTitle>
          <DialogDescription className="sr-only">{editing ? t('connections.dialog.editTitle') : t('connections.dialog.createTitle')}</DialogDescription>
        </DialogHeader>
        {errorMessage ? (
          <div role="alert" className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive">
            <span className="min-w-0 flex-1">{errorMessage}</span>
            <button type="button" onClick={onDismissError} aria-label={t('connections.dialog.dismissError')} className="shrink-0 rounded p-0.5 hover:bg-destructive/10">
              <X className="size-3.5" />
            </button>
          </div>
        ) : null}
        <div data-connection-form-fields className="min-h-0 overflow-y-auto overscroll-contain">
        <fieldset disabled={saving} className="grid min-w-0 gap-4 px-1 py-2">
          <div className="grid gap-2">
            <Label htmlFor="connection-name">{t('connections.dialog.name')}</Label>
            <Input id="connection-name" value={name} onChange={(event) => setName(event.target.value)} placeholder={t('connections.dialog.namePlaceholder')} autoFocus />
          </div>
          <div className="grid grid-cols-[minmax(0,1fr)_5.5rem] gap-3">
            <div className="grid gap-2">
              <Label htmlFor="connection-host">{t('connections.dialog.host')}</Label>
              <Input id="connection-host" value={host} onChange={(event) => setHost(event.target.value)} placeholder={t('connections.dialog.hostPlaceholder')} />
            </div>
            <div className="grid gap-2">
              <Label htmlFor="connection-port">{t('connections.dialog.port')}</Label>
              <Input id="connection-port" type="number" min={1} max={65535} value={port} onChange={(event) => setPort(event.target.value)} />
            </div>
          </div>
          <div className="grid gap-2">
            <Label htmlFor="connection-username">{t('connections.dialog.username')}</Label>
            <Input id="connection-username" value={username} onChange={(event) => setUsername(event.target.value)} />
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div className="grid gap-2">
              <Label>{t('connections.dialog.authMethod')}</Label>
              <Select value={authMethod} onValueChange={(value) => setAuthMethod(value as ConnectionAuthMethod)}>
                <SelectTrigger><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="password">{t('connections.dialog.authPassword')}</SelectItem>
                  <SelectItem value="publicKey">{t('connections.dialog.authPublicKey')}</SelectItem>
                </SelectContent>
              </Select>
            </div>
            <div className="grid gap-2">
              <Label>{t('connections.dialog.env')}</Label>
              <Select value={env} onValueChange={(value) => setEnv(value as ConnectionEnvironment)}>
                <SelectTrigger><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="test">{t('connections.dialog.envTest')}</SelectItem>
                  <SelectItem value="stage">{t('connections.dialog.envStage')}</SelectItem>
                  <SelectItem value="prod">{t('connections.dialog.envProd')}</SelectItem>
                </SelectContent>
              </Select>
            </div>
          </div>
          {authMethod === 'publicKey' ? (
            <div className="grid gap-2">
              <Label htmlFor="connection-key-path">{t('connections.dialog.keyPath')}</Label>
              <Input id="connection-key-path" value={keyPath} onChange={(event) => setKeyPath(event.target.value)} placeholder={t('connections.dialog.keyPathPlaceholder')} />
            </div>
          ) : null}
          <div className="grid gap-2">
            <Label>{authMethod === 'publicKey' ? t('connections.dialog.keyPassphrase') : t('connections.dialog.secret')}</Label>
            <div className="flex items-center gap-3">
              <Input type="password" value={secret} onChange={(event) => setSecret(event.target.value)} />
              <label className="flex shrink-0 items-center gap-2 text-sm text-muted-foreground">
                <Checkbox checked={saveSecret} onCheckedChange={(checked) => setSaveSecret(checked === true)} />
                {t('connections.dialog.saveSecret')}
              </label>
            </div>
            <p className="text-xs text-muted-foreground">{t('connections.dialog.saveSecretHint')}</p>
            {authMethod === 'password' ? (
              <p className="text-xs text-muted-foreground">{t('connections.dialog.dynamicPasswordHint')}</p>
            ) : null}
          </div>
          {editing?.credentialRef ? (
            <label className="flex items-center gap-2 text-sm text-muted-foreground">
              <Checkbox checked={clearSecret} onCheckedChange={(checked) => setClearSecret(checked === true)} />
              {t('connections.dialog.clearSecret')}
            </label>
          ) : null}
          <div className="grid gap-2">
            <Label>{t('connections.dialog.jump')}</Label>
            <Select value={jumpRef || NO_JUMP_VALUE} onValueChange={(value) => setJumpRef(value === NO_JUMP_VALUE ? '' : value)}>
              <SelectTrigger><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value={NO_JUMP_VALUE}>{t('connections.dialog.jumpNone')}</SelectItem>
                {jumpOptions.map((option) => (
                  <SelectItem key={option.id} value={option.id}>
                    {option.name}{option.id === editing?.jumpRef && editing.jumpMissing ? ` (${t('connections.management.jumpMissing')})` : ''}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          {env === 'prod' ? <p className="rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-xs text-destructive">{t('connections.dialog.prodWarning')}</p> : null}
        </fieldset>
        </div>
        <DialogFooter className="shrink-0">
          <Button variant="ghost" onClick={onClose} disabled={saving}>{t('connections.dialog.cancel')}</Button>
          <Button onClick={submit} disabled={!validated || saving}>{saving && <Loader2 className="size-4 animate-spin" />}{t('connections.dialog.save')}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
