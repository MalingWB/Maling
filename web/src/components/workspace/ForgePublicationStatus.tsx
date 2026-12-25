import { useTranslation } from 'react-i18next';
import { CircleCheck, CircleDashed, CircleHelp, FilePenLine, TriangleAlert } from 'lucide-react';
import { cn } from '@/lib/utils';
import type { ForgeMemberPublicationVm } from '../../types';

const appearance = {
  published: [CircleCheck, 'text-accent-foreground/80'],
  modified: [FilePenLine, 'text-gold-warning'],
  pending: [TriangleAlert, 'text-gold-warning'],
  unverified: [CircleHelp, 'text-muted-foreground'],
  unpublished: [CircleDashed, 'text-muted-foreground'],
} as const satisfies Record<ForgeMemberPublicationVm['state'], readonly [typeof CircleCheck, string]>;

export function ForgePublicationStatus({ publication }: { publication?: ForgeMemberPublicationVm }) {
  const { t } = useTranslation();
  const reported = publication?.state ?? 'unpublished';
  const state = Object.hasOwn(appearance, reported) ? reported : 'unverified';
  const [Icon, tone] = appearance[state];
  return (
    <p data-forge-publication={state} className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
      <Icon className={cn('size-3 shrink-0', tone)} aria-hidden="true" />
      <span className="min-w-0 truncate">{t(`forge.preview.publication.${state}`)}</span>
    </p>
  );
}
