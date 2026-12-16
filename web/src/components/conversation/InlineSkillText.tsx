import { Fragment, useMemo } from 'react';
import { WandSparkles } from 'lucide-react';
import { skillRanges } from '@/lib/inline-skill';

/** Keep the hidden delimiters in the text flow so the native caret and line breaks match. */
export function InlineSkillText({ text }: { text: string }) {
  const skills = useMemo(() => skillRanges(text), [text]);
  if (!skills.length) return <>{text}</>;
  return <>
    {skills.map((r, index) => <Fragment key={r.from}>
      {text.slice(skills[index - 1]?.to ?? 0, r.from)}
      <span data-inline-skill={r.name} className="rounded-full bg-muted/70 py-0.5 text-foreground [box-decoration-break:clone]">
        <span className="relative text-transparent">〔✦<WandSparkles aria-hidden="true"
          className="absolute inset-y-0 left-1/2 my-auto size-3.5 -translate-x-1/2 text-foreground" /></span>
        {r.name}<span className="text-transparent">〕</span>
      </span>
    </Fragment>)}
    {text.slice(skills[skills.length - 1].to)}
  </>;
}
