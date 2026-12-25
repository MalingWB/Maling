import { LoaderCircle } from 'lucide-react';
import { Switch } from '@/components/ui/switch';

export function SettingsToggleRow({ id, label, description, checked, disabled, loadingLabel, onCheckedChange }: {
  id: string;
  label: string;
  description: string;
  checked: boolean;
  disabled?: boolean;
  loadingLabel?: string;
  onCheckedChange: (checked: boolean) => void;
}) {
  return <div data-settings-toggle-row className="flex w-full min-w-0 items-center justify-between gap-4 py-3">
    <label htmlFor={id} className="min-w-0 flex-1 cursor-pointer space-y-1 [overflow-wrap:anywhere]">
      <span className="block text-sm font-medium text-foreground">{label}</span>
      <span id={`${id}-description`} className="block text-xs text-muted-foreground">{description}</span>
    </label>
    <div className="flex shrink-0 items-center gap-2">
      {loadingLabel && <LoaderCircle role="status" aria-label={loadingLabel} className="size-3.5 animate-spin text-muted-foreground" />}
      <Switch id={id} checked={checked} disabled={disabled} onCheckedChange={onCheckedChange} aria-label={label} aria-describedby={`${id}-description`} />
    </div>
  </div>;
}
