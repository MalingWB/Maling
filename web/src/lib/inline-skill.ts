/** Explicit draft notation: unlike /commands, ordinary slashes never become references. */
const references = /〔✦([\p{L}\p{N}._:-]+)〕/gu;

export function inlineSkill(name: string) {
  return `〔✦${name}〕`;
}

export function skillRanges(text: string) {
  if (!text.includes('〔✦')) return [];
  return Array.from(text.matchAll(references), match => ({
    name: match[1], from: match.index!, to: match.index! + match[0].length,
  }));
}

export function skillLabelText(text: string) {
  return text.replace(references, '$1');
}

export function insertSkill(text: string, from: number, to: number, name: string) {
  if (from !== to) {
    const overlaps = skillRanges(text).filter(r => r.from < to && r.to > from);
    if (overlaps.length) {
      from = Math.min(from, overlaps[0].from);
      to = Math.max(to, overlaps[overlaps.length - 1].to);
    }
  } else {
    const token = skillRanges(text).find(r => r.from < from && r.to > from);
    if (token) from = to = token.to;
  }
  const inserted = inlineSkill(name);
  return { input: text.slice(0, from) + inserted + text.slice(to), caret: from + inserted.length };
}

export function unavailableSkill(text: string, available: readonly { name: string }[]) {
  if (!text.includes('〔✦')) return undefined;
  const names = new Set(available.map(item => item.name));
  return skillRanges(text).find(ref => !names.has(ref.name))?.name;
}
