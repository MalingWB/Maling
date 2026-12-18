import { Fragment, useMemo } from 'react';
import { WandSparkles } from 'lucide-react';
import { skillRanges } from '@/lib/inline-skill';
import { cn } from '@/lib/utils';
import { ComposerChipRemoveButton } from './ComposerChipRemoveButton';

type SkillRange = ReturnType<typeof skillRanges>[number];

/** Keep the hidden delimiters in the text flow so the native caret and line breaks match. */
export function InlineSkillText({ text, ranges, onRemove }: {
  text: string;
  ranges?: readonly SkillRange[];
  onRemove?: (range: SkillRange) => void;
}) {
  const skills = useMemo(() => ranges ?? skillRanges(text), [ranges, text]);
  if (!skills.length) return <>{text}</>;
  // The textarea already exposes the draft text. Only the buttons belong in the accessibility tree.
  const plainText = (value: string) => onRemove && value ? <span aria-hidden="true">{value}</span> : value;
  return <>
    {skills.map((r, index) => <Fragment key={r.from}>
      {plainText(text.slice(skills[index - 1]?.to ?? 0, r.from))}
      <span data-inline-skill={r.name} className={cn('rounded-full bg-muted/70 py-0.5 text-foreground [box-decoration-break:clone]',
        onRemove && 'group/chip pointer-events-auto')}>
        <span className="relative text-transparent">
          <span aria-hidden="true">〔✦</span>
          {onRemove ? (
            <ComposerChipRemoveButton name={r.name} onRemove={() => onRemove(r)}
              className="absolute inset-y-0 left-1/2 z-[2] my-auto -translate-x-1/2 rounded-full">
              <WandSparkles aria-hidden="true" className="size-3.5" />
            </ComposerChipRemoveButton>
          ) : (
            <WandSparkles aria-hidden="true" className="absolute inset-y-0 left-1/2 my-auto size-3.5 -translate-x-1/2 text-foreground" />
          )}
        </span>
        {plainText(r.name)}<span aria-hidden="true" className="text-transparent">〕</span>
      </span>
    </Fragment>)}
    {plainText(text.slice(skills[skills.length - 1].to))}
  </>;
}
