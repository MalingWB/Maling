import { cn } from '@/lib/utils';

export function fileTreeRowStateClassName(selected: boolean, focused: boolean) {
  return cn(
    'text-muted-foreground hover:bg-accent/60 hover:text-foreground',
    // Selection is the accent surface and text only; an inset edge bar wrapped around the rounded
    // corners read as a bright arc on the left of the row in the dark themes.
    selected && 'bg-accent text-accent-foreground hover:bg-accent hover:text-accent-foreground',
    focused && !selected && 'ring-1 ring-inset ring-ring/60',
  );
}

export function fileTreeIconStateClassName(selected: boolean) {
  return selected
    ? 'text-accent-foreground'
    : 'text-foreground/65 group-hover:text-foreground';
}
