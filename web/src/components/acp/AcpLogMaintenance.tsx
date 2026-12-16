import { useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { cancelAcpLogInspection, inspectAcpLogDamage, reenterAcpSession, repairAcpLogTail } from '@/api';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { displayAppError } from '@/i18n';
import { formatLocalDateTime } from '@/lib/datetime';
import type { AcpAttemptWorkspaceLocator, AcpLogInspectionVm, AcpLogRepairVm } from '@/types';

type MaintenanceProps = { locator: AcpAttemptWorkspaceLocator } & (
  | { kind: 'timeline'; onRepaired: (result: AcpLogRepairVm) => void | Promise<void>; onPending: (error: unknown) => void }
  | { kind: 'raw'; onRepaired: () => void | Promise<void> }
);

export function AcpLogMaintenance(props: MaintenanceProps) {
  const readOnly = useReadOnlyExperience();
  const { locator, kind } = props;
  if (readOnly || !locator.projectId?.trim() || (kind === 'raw' && locator.branchId !== 'root')) return null;
  const target = { ...locator, taskUuid: locator.taskUuid?.trim() || undefined };
  return <MaintenanceActions key={JSON.stringify([target, kind])} {...props} locator={target} />;
}

function MaintenanceActions(props: MaintenanceProps) {
  const { locator, kind, onRepaired } = props;
  const { t } = useTranslation();
  const active = useRef<{ requestId?: string } | null>(null);
  const [phase, setPhase] = useState<'idle' | 'inspecting' | 'repairing' | 'rechecking'>('idle');
  const [rawPending, setRawPending] = useState(false);
  const [inspection, setInspection] = useState<AcpLogInspectionVm | null>(null);
  const [error, setError] = useState<unknown>(null);
  useLayoutEffect(() => () => {
    const requestId = active.current?.requestId;
    active.current = null;
    if (requestId) void cancelAcpLogInspection(requestId).catch(reason => console.warn(reason));
  }, []);

  function reportFailure(reason: unknown) {
    if (reason && typeof reason === 'object' && 'code' in reason && reason.code === 'acp.log-maintenance-pending') {
      if (props.kind === 'timeline') return props.onPending(reason);
      setRawPending(true);
    }
    setError(reason);
  }

  async function recheckRaw() {
    if (props.kind !== 'raw' || active.current) return;
    const owner = {};
    active.current = owner;
    setPhase('rechecking');
    try {
      const result = await reenterAcpSession(locator);
      if (active.current !== owner) return;
      if (result.rawWarning || result.rawMaintenancePending) {
        setError({ code: result.rawWarning || 'acp.log-maintenance-pending', params: {} });
        return;
      }
      setRawPending(false);
      setError(null);
      await props.onRepaired();
    } catch (reason) {
      if (active.current === owner) setError(reason);
    } finally {
      if (active.current === owner) {
        active.current = null;
        setPhase('idle');
      }
    }
  }

  async function inspect() {
    if (active.current || inspection) return;
    const owner = { requestId: crypto.randomUUID() };
    active.current = owner;
    setPhase('inspecting');
    setError(null);
    try {
      const result = await inspectAcpLogDamage({ ...locator, kind, requestId: owner.requestId });
      if (active.current !== owner) return;
      if (result.kind !== kind || !result.canRepair || !result.token) {
        setError({ code: 'acp.log-unsupported-damage', params: {} });
        return;
      }
      setInspection(result);
    } catch (reason) {
      if (active.current === owner) reportFailure(reason);
    } finally {
      if (active.current === owner) {
        active.current = null;
        setPhase('idle');
      }
    }
  }

  async function cancelInspection() {
    const requestId = active.current?.requestId;
    if (!requestId) return;
    const cancelling = {};
    active.current = cancelling;
    try {
      await cancelAcpLogInspection(requestId);
    } catch (reason) {
      if (active.current === cancelling) setError(reason);
    } finally {
      if (active.current === cancelling) {
        active.current = null;
        setPhase('idle');
      }
    }
  }

  async function repair() {
    if (active.current || !inspection?.token) return;
    const owner = {};
    active.current = owner;
    setInspection(null);
    setPhase('repairing');
    try {
      const result = await repairAcpLogTail({ ...locator, kind, token: inspection.token });
      if (active.current !== owner) return;
      if (result.state !== 'repaired' && result.state !== 'alreadyCompleted') {
        setError({ code: 'acp.log-recheck-required', params: {} });
        return;
      }
      await onRepaired(result);
    } catch (reason) {
      if (active.current === owner) reportFailure(reason);
    } finally {
      if (active.current === owner) {
        active.current = null;
        setPhase('idle');
      }
    }
  }

  return (
    <>
      {rawPending ? (
        <Button type="button" size="sm" variant="outline" data-acp-reentry-retry
          disabled={phase !== 'idle'} onClick={() => void recheckRaw()}>
          {phase === 'rechecking' ? t('acp.logMaintenance.inspecting') : t('common.retry')}
        </Button>
      ) : (
        <Button type="button" size="sm" variant="outline" data-acp-inspect={kind}
          disabled={phase !== 'idle'} onClick={() => void inspect()}>
          {phase === 'inspecting' ? t('acp.logMaintenance.inspecting') : phase === 'repairing'
            ? t('acp.logMaintenance.repairing') : t(`acp.logMaintenance.inspect.${kind}`)}
        </Button>
      )}
      {phase === 'inspecting' && (
        <Button type="button" size="sm" variant="ghost" data-acp-inspection-cancel onClick={() => void cancelInspection()}>
          {t('common.cancel')}
        </Button>
      )}
      {error != null && (
        <span role="alert" data-acp-maintenance-error className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
          {displayAppError(t, error)}
        </span>
      )}
      <AlertDialog open={!!inspection} onOpenChange={open => { if (!open) setInspection(null); }}>
        {inspection && (
          <AlertDialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto [overflow-wrap:anywhere]">
            <AlertDialogHeader>
              <AlertDialogTitle>{t(`acp.logMaintenance.title.${kind}`)}</AlertDialogTitle>
              <AlertDialogDescription className="space-y-2 text-left" asChild>
                <div>
                  <p>{t('acp.logMaintenance.summary', {
                    records: inspection.retainedRecords, offset: inspection.damageOffset, bytes: inspection.damageBytes,
                  })}</p>
                  {inspection.lastTrustedAt && (
                    <p>{t('acp.logMaintenance.lastTrusted', { time: formatLocalDateTime(inspection.lastTrustedAt) })}</p>
                  )}
                  <p>{t('acp.logMaintenance.backup')}</p>
                  <p className="font-medium text-foreground">
                    {kind === 'raw' ? t('acp.logMaintenance.rawOnly') : inspection.historyOnly
                      ? t('errors.acp.log-history-only') : t('acp.logMaintenance.recheck')}
                  </p>
                </div>
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel data-acp-repair-cancel>{t('common.cancel')}</AlertDialogCancel>
              <AlertDialogAction className="h-auto whitespace-normal" data-acp-repair={kind}
                onClick={() => void repair()}>
                {t('acp.logMaintenance.confirm')}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        )}
      </AlertDialog>
    </>
  );
}
