import cursorIcon from '@/assets/editors/cursor.svg';
import jetbrainsIcon from '@/assets/editors/jetbrains.svg';
import traeIcon from '@/assets/editors/trae.svg';
import vscodiumIcon from '@/assets/editors/vscodium.svg';
import vscodeIcon from '@/assets/editors/vscode.svg';
import windsurfIcon from '@/assets/editors/windsurf.svg';
import { useEffect, useState } from 'react';
import { externalAppIcon } from '@/api';
import { cn } from '@/lib/utils';

/** Brand glyphs shipped with the app (`web/src/assets/editors/`); Insiders shares the VS Code mark. */
const BRAND_ICONS: Record<string, string> = {
  vscode: vscodeIcon,
  'vscode-insiders': vscodeIcon,
  vscodium: vscodiumIcon,
  cursor: cursorIcon,
  windsurf: windsurfIcon,
  trae: traeIcon,
  jetbrains: jetbrainsIcon,
};

/** One in-flight or settled read per app id: icons never change while the app runs. */
const iconReads = new Map<string, Promise<string | null>>();

function readIcon(appId: string): Promise<string | null> {
  let read = iconReads.get(appId);
  if (!read) {
    // A platform without the command (or a test double without it) simply shows no icon.
    read = Promise.resolve()
      .then(() => externalAppIcon(appId))
      .catch(() => null);
    iconReads.set(appId, read);
  }
  return read;
}

/**
 * The executable's own icon as a data URL, `null` while loading or when the app has none (not
 * installed, or a platform without icon extraction). Every installed product shows the mark the
 * shell shows, so IDEA and PyCharm stop sharing one JetBrains glyph and custom commands get one too.
 */
export function useExternalAppIcon(appId: string | undefined): string | null {
  const [icon, setIcon] = useState<string | null>(null);
  useEffect(() => {
    if (!appId) return;
    let current = true;
    void readIcon(appId).then((base64) => {
      if (current) setIcon(base64 ? `data:image/png;base64,${base64}` : null);
    });
    return () => { current = false; };
  }, [appId]);
  return icon;
}

interface ExternalAppIconProps {
  iconKey: string;
  label: string;
  /** Resolves the executable's own icon; without it only the shipped mark or a monogram shows. */
  appId?: string;
  className?: string;
}

/**
 * Brand mark for an external application: the executable's icon when it has one, else a shipped
 * mark, else a monogram (which is also why custom labels are required).
 */
export function ExternalAppIcon({ iconKey, label, appId, className }: ExternalAppIconProps) {
  const icon = useExternalAppIcon(appId);
  if (icon) {
    return <img src={icon} alt="" aria-hidden="true" draggable={false} className={cn('size-4 object-contain', className)} />;
  }
  const src = BRAND_ICONS[iconKey];
  if (src) {
    return <img src={src} alt="" aria-hidden="true" draggable={false} className={cn('size-4 object-contain', className)} />;
  }
  const initial = label.trim().charAt(0).toUpperCase() || '?';
  return (
    <span
      aria-hidden="true"
      className={cn('flex size-4 items-center justify-center rounded-[0.3rem] bg-foreground/12 text-[10px] font-semibold leading-none text-foreground', className)}
    >
      {initial}
    </span>
  );
}
