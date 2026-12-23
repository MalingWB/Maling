import { useLayoutEffect, useRef, useState } from 'react';
import { Loader2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { checkWorkflowDependency, grantWorkflowDependency, listWorkflowDependencyServers, pickWorkflowDependency, revokeWorkflowDependency } from '@/api';
import { forgeCommandErrorText } from '@/lib/forge-errors';
import { DEPENDENCY_LIMIT, EXTERNAL_DEPENDENCIES, FILE_DEPENDENCIES, NAME_LIMIT, PURPOSE_LIMIT, executableKinds, validText } from '@/lib/workflow-dependency';
import type { ConversationWorkspaceVm, DependencyGrant, DependencyKind, DependencyTarget, WorkflowDependency, WorkflowWorkerNodeDsl } from '@/types';
import { DependencyCaption, DependencyUsageField, TargetProjectSelect } from './DependencyFields';
import { useReadOnlyExperience } from './ReadOnlyExperience';
import { Button } from './ui/button';
import { Input } from './ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from './ui/select';
import { Textarea } from './ui/textarea';

export type DependencyScope = {
  projects?: ConversationWorkspaceVm[];
  projectId?: string;
  templateId?: string | null;
  savedTarget?: Pick<DependencyTarget, 'templateId' | 'updatedAt'>;
  focusId?: string;
  disabled?: boolean;
};

const buttonClass = 'h-auto max-w-full whitespace-normal break-words px-2 py-1 text-xs';
const grantByteLimit = 16 * 1024;
const argumentLimit = 64;

export function WorkerDependencies({ scope, node, onChange }: {
  scope?: DependencyScope;
  node: WorkflowWorkerNodeDsl;
  onChange: (items: WorkflowDependency[] | undefined) => void;
}) {
  const { t } = useTranslation();
  const readOnly = useReadOnlyExperience();
  const disabled = readOnly || !!scope?.disabled;
  const [selected, setSelected] = useState(() => scope?.projectId ?? (scope?.projects?.length === 1 ? scope.projects[0].projectId : ''));
  const target = scope?.projects?.find(project => project.projectId === selected);
  // A scoped task editor may import a file for that task, but cannot grant a template capability.
  const projectId = scope?.projects ? target?.projectId : scope?.projectId;
  const items = node.dependencies ?? [];
  const [edit, setEdit] = useState<{ id?: string } | null>(null);
  const focus = useRef<HTMLLIElement | null>(null);
  useLayoutEffect(() => {
    if (scope?.focusId) focus.current?.scrollIntoView?.({ block: 'nearest' });
  }, [scope?.focusId]);
  const commit = (next: WorkflowDependency[]) => {
    setEdit(null);
    onChange(next.length ? next : undefined);
  };
  const form = (original?: WorkflowDependency) => <DependencyDefinitionForm
    key={projectId} original={original} projectId={projectId} disabled={disabled}
    others={items.filter(item => item.id !== original?.id)} onCancel={() => setEdit(null)}
    onCommit={next => commit(original ? items.map(item => item.id === original.id ? next : item) : [...items, next])} />;
  return <section data-worker-dependencies className="min-w-0 space-y-2 px-3 text-xs">
    <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
      <strong className="break-words text-sm">{t('workflowDependency.title')}{items.length ? ` · ${items.length}` : ''}</strong>
      <Button type="button" data-dependency-add size="sm" className={buttonClass} variant="outline"
        disabled={disabled || !!edit || items.length >= DEPENDENCY_LIMIT} onClick={() => setEdit({})}>{t('workflowDependency.add')}</Button>
    </div>
    {!!scope?.projects?.length && (!!edit || items.some(item => item.usage === 'required')) && <>
      <TargetProjectSelect target={target} workspaces={scope.projects} disabled={disabled} onChange={setSelected} />
      {target && <p className="break-all text-muted-foreground">{target.workspacePath}</p>}
    </>}
    {edit && !edit.id && form()}
    <ul className="min-w-0 divide-y divide-border/40">{items.map(item => {
      const required = item.usage === 'required';
      const supported = executableKinds.has(item.kind) || !!item.digest;
      return <li key={item.id} ref={scope?.focusId === item.id ? focus : undefined} data-worker-dependency={item.id}
        className="min-w-0 space-y-1.5 py-2">
        <DependencyCaption item={item} />
        <p className="break-all leading-relaxed">{item.purpose}</p>
        {edit?.id === item.id ? form(item) : <>
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <DependencyUsageField value={item.usage} disabled={disabled || !!edit}
              onChange={usage => commit(items.map(other => other.id === item.id ? { ...item, usage } : other))} />
            <Button type="button" data-dependency-replace size="sm" variant="ghost" className={buttonClass}
              disabled={disabled || !!edit} onClick={() => setEdit({ id: item.id })}>{t('workflowDependency.replace')}</Button>
            <Button type="button" data-dependency-remove size="sm" variant="ghost" className={buttonClass}
              disabled={disabled || !!edit} onClick={() => commit(items.filter(other => other.id !== item.id))}>{t('common.remove')}</Button>
          </div>
          {required && !supported && <p className="break-words text-muted-foreground">{t('errors.workflow-dependency.unsupported')}</p>}
          {required && supported && !scope?.savedTarget && !!scope?.projects?.length &&
            <p className="break-words text-muted-foreground">{t('workflowDependency.saveFirst')}</p>}
          {required && supported && scope?.savedTarget && target && !readOnly &&
            <DependencyAccess key={JSON.stringify([target.projectId, scope.savedTarget.updatedAt])}
              projectId={target.projectId} disabled={disabled || !!edit} item={item}
              target={{ ...scope.savedTarget, workerId: node.id, dependencyId: item.id }} />}
        </>}
      </li>;
    })}</ul>
  </section>;
}

/** Native selection never accepts a path typed into JSON. The picker edits only this local form. */
function DependencyDefinitionForm({ original, projectId, disabled, others, onCommit, onCancel }: {
  original?: WorkflowDependency;
  projectId?: string;
  disabled: boolean;
  others: WorkflowDependency[];
  onCommit: (item: WorkflowDependency) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const [method, setMethod] = useState<'retain' | 'external'>(original?.digest ? 'retain' : 'external');
  const [kind, setKind] = useState<DependencyKind>(original?.kind ?? 'cli');
  const [picked, setPicked] = useState(original?.digest ? original : undefined);
  const [name, setName] = useState(original?.name ?? '');
  const [purpose, setPurpose] = useState(original?.purpose ?? '');
  const [usage, setUsage] = useState(original?.usage ?? 'optional');
  const [status, setStatus] = useState<{ loading: true } | { loading: false; error?: string }>({ loading: false });
  const picking = useRef(false);
  const loading = disabled || status.loading;
  const file = method === 'retain';
  const duplicate = file && picked && others.some(item => item.id === picked.id);
  const valid = !loading && !duplicate && validText(purpose.trim(), PURPOSE_LIMIT)
    && (file ? !!picked : validText(name.trim(), NAME_LIMIT));
  const pick = async () => {
    if (!projectId || picking.current || loading) return;
    picking.current = true;
    setStatus({ loading: true });
    try {
      const result = await pickWorkflowDependency(projectId, kind);
      if (result) setPicked(result);
      setStatus({ loading: false });
    } catch (error) {
      setStatus({ loading: false, error: forgeCommandErrorText(t, error) ?? t('common.operationFailed') });
    } finally {
      picking.current = false;
    }
  };
  const commit = () => {
    if (!valid) return;
    const item = file ? picked : {
      id: original && !original.digest && original.kind === kind && original.name === name.trim() ? original.id : crypto.randomUUID(),
      name: name.trim(), kind,
    };
    if (item) onCommit({ ...item, usage, purpose: purpose.trim() });
  };
  return <fieldset data-dependency-definition disabled={loading} className="min-w-0 space-y-2 py-1">
    <Select value={method} disabled={loading} onValueChange={value => {
      setMethod(value as 'retain' | 'external');
      setKind(value === 'retain' ? FILE_DEPENDENCIES[0] : EXTERNAL_DEPENDENCIES[0]);
      setPicked(undefined);
      setName('');
      setStatus({ loading: false });
    }}>
      <SelectTrigger size="sm" className="w-full min-w-0" aria-label={t('workflowDependency.method')}><SelectValue /></SelectTrigger>
      <SelectContent>
        <SelectItem value="external">{t('workflowDependency.action.external')}</SelectItem>
        <SelectItem value="retain" disabled={!projectId}>{t('workflowDependency.action.retain')}</SelectItem>
      </SelectContent>
    </Select>
    <Select value={kind} disabled={loading} onValueChange={value => {
      setKind(value as DependencyKind); setPicked(undefined); setStatus({ loading: false });
    }}>
      <SelectTrigger size="sm" className="w-full min-w-0" aria-label={t('workflowDependency.type')}><SelectValue /></SelectTrigger>
      <SelectContent>{(file ? FILE_DEPENDENCIES : EXTERNAL_DEPENDENCIES).map(value =>
        <SelectItem value={value} key={value}>{t(`workflowDependency.kind.${value}`)}</SelectItem>)}</SelectContent>
    </Select>
    {file ? <>
      {picked && <DependencyCaption item={picked} />}
      <Button type="button" data-dependency-pick variant="outline" size="sm" disabled={loading || !projectId} className={buttonClass} onClick={() => void pick()}>
        {status.loading && <Loader2 role="status" className="size-3 animate-spin" />}{t('workflowDependency.pick')}
      </Button>
    </> : <Input data-dependency-name aria-label={t('workflowDependency.name')} placeholder={t('workflowDependency.name')}
      value={name} maxLength={NAME_LIMIT} onChange={event => setName(event.target.value)} />}
    <Input data-dependency-purpose aria-label={t('workflowDependency.purpose')} placeholder={t('workflowDependency.purpose')}
      value={purpose} maxLength={PURPOSE_LIMIT} onChange={event => setPurpose(event.target.value)} />
    <DependencyUsageField value={usage} disabled={loading} onChange={setUsage} />
    {duplicate && <p role="alert" className="break-words text-destructive">{t('errors.workflow-dependency.invalid')}</p>}
    {!status.loading && status.error && <p role="alert" className="break-all text-destructive">{status.error}</p>}
    <div className="flex flex-wrap gap-1.5">
      <Button type="button" size="sm" data-dependency-commit className={buttonClass} disabled={!valid} onClick={commit}>{t('common.confirm')}</Button>
      <Button type="button" size="sm" variant="ghost" className={buttonClass} onClick={onCancel}>{t('common.cancel')}</Button>
    </div>
  </fieldset>;
}

type AccessOperation = 'check' | 'grant' | 'revoke' | 'servers';
type AccessStatus = { pending?: AccessOperation; error?: string; success?: 'verified' | 'granted' | 'revoked' };

/** No automatic probes. Local status and inputs are discarded with the saved revision or project. */
function DependencyAccess({ projectId, target, item, disabled }: {
  projectId: string; target: DependencyTarget; item: WorkflowDependency; disabled: boolean;
}) {
  const { t } = useTranslation();
  const [status, setStatus] = useState<AccessStatus>({});
  const [servers, setServers] = useState<Array<{ id: string; name: string }> | null>(null);
  const inFlight = useRef(false);
  const locked = disabled || !!status.pending;
  const run = async (operation: AccessOperation, grant?: DependencyGrant) => {
    if (inFlight.current || locked) return;
    inFlight.current = true;
    setStatus({ pending: operation });
    try {
      if (operation === 'check') {
        await checkWorkflowDependency(projectId, target);
        setStatus({ success: 'verified' });
      } else if (operation === 'revoke') {
        await revokeWorkflowDependency(projectId, target);
        setStatus({ success: 'revoked' });
      } else if (operation === 'servers') {
        const options = item.kind === 'mcp' ? await listWorkflowDependencyServers(projectId) : [];
        if (item.kind === 'mcp' && !options.length) setStatus({ error: t('workflowDependency.noServers') });
        else { setServers(options); setStatus({}); }
      } else if (grant) {
        if (await grantWorkflowDependency(projectId, target, grant)) {
          setServers(null);
          setStatus({ success: 'granted' });
        } else setStatus({});
      }
    } catch (error) {
      setStatus({ error: forgeCommandErrorText(t, error) ?? t('common.operationFailed') });
    } finally {
      inFlight.current = false;
    }
  };
  const action = (operation: Exclude<AccessOperation, 'grant'>) => <Button type="button" variant="outline" size="sm"
    data-dependency-operation={operation} disabled={locked} className={buttonClass} onClick={() => void run(operation)}>
    {status.pending === operation && <Loader2 role="status" className="size-3 animate-spin" />}
    {t(`workflowDependency.${operation === 'servers' ? 'grant' : operation}`)}
  </Button>;
  return <div className="min-w-0 space-y-1.5">
    {servers ? <GrantEditor kind={item.kind} servers={servers} disabled={locked} pending={status.pending === 'grant'}
      onCancel={() => { setServers(null); setStatus({}); }} onGrant={grant => void run('grant', grant)} /> :
      <div className="flex min-w-0 flex-wrap gap-1.5">
        {action('check')}
        {executableKinds.has(item.kind) && <>{action('servers')}{action('revoke')}</>}
      </div>}
    {status.error && <p role="alert" className="break-all text-destructive">{status.error}</p>}
    {status.success && <p role="status" className="break-words text-muted-foreground">{t(`workflowDependency.${status.success}`)}</p>}
  </div>;
}

function GrantEditor({ kind, servers, pending, disabled, onGrant, onCancel }: {
  kind: DependencyKind; servers: Array<{ id: string; name: string }>; pending: boolean; disabled: boolean;
  onGrant: (grant: DependencyGrant) => void; onCancel: () => void;
}) {
  const { t } = useTranslation();
  const [serverId, setServerId] = useState('');
  const [tool, setTool] = useState('');
  const [input, setInput] = useState(kind === 'mcp' ? '{}' : '');
  const grant = grantInput(kind, input, serverId, tool);
  const argsLabel = t(kind === 'mcp' ? 'workflowDependency.arguments' : 'workflowDependency.args');
  return <fieldset className="min-w-0 space-y-2" disabled={disabled}>
    <p className="break-words text-muted-foreground">{t('workflowDependency.grantScope')}</p>
    {kind === 'mcp' ? <>
      <Select value={serverId} disabled={disabled} onValueChange={setServerId}>
        <SelectTrigger size="sm" className="w-full min-w-0" aria-label={t('workflowDependency.server')}><SelectValue placeholder={t('workflowDependency.server')} /></SelectTrigger>
        <SelectContent>{servers.map(server => <SelectItem key={server.id} value={server.id}>{server.name} · {server.id}</SelectItem>)}</SelectContent>
      </Select>
      <Input data-dependency-tool value={tool} placeholder={t('workflowDependency.tool')} aria-label={t('workflowDependency.tool')}
        onChange={event => setTool(event.target.value)} />
    </> : <p className="break-words text-muted-foreground">{t(kind === 'script' ? 'workflowDependency.interpreter' : 'workflowDependency.executable')}</p>}
    <label className="block break-words">{argsLabel}
      <Textarea data-dependency-args value={input} autoComplete="off" spellCheck={false} className="mt-1 min-w-0 font-mono text-xs"
        maxLength={grantByteLimit} onChange={event => setInput(event.target.value)} />
    </label>
    {!grant && (kind !== 'mcp' || (!!serverId && !!tool)) && <p role="alert" className="text-destructive">{t('workflowDependency.invalidGrant')}</p>}
    <div className="flex min-w-0 flex-wrap gap-1.5">
      <Button type="button" data-dependency-operation="grant" size="sm" disabled={disabled || !grant} className={buttonClass}
        onClick={() => grant && onGrant(grant)}>{pending && <Loader2 role="status" className="size-3 animate-spin" />}{t('workflowDependency.authorize')}</Button>
      <Button type="button" variant="ghost" size="sm" className={buttonClass} onClick={onCancel}>{t('common.cancel')}</Button>
    </div>
  </fieldset>;
}

function grantInput(kind: DependencyKind, input: string, serverId: string, tool: string): DependencyGrant | null {
  let grant: DependencyGrant;
  if (kind === 'mcp') {
    if (!serverId || !/^[A-Za-z0-9_.-]{1,128}$/.test(tool)) return null;
    try {
      const args: unknown = JSON.parse(input);
      if (!args || typeof args !== 'object' || Array.isArray(args)) return null;
      grant = { kind, serverId, tool, arguments: args as Record<string, unknown> };
    } catch { return null; }
  } else if (kind === 'cli' || kind === 'script') {
    const args = input ? input.split(/\r?\n/) : [];
    if (args.length > argumentLimit || input.includes('\0')) return null;
    grant = { kind, args };
  } else return null;
  try {
    return new TextEncoder().encode(JSON.stringify(grant)).length <= grantByteLimit ? grant : null;
  } catch { return null; }
}
