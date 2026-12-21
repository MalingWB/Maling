/** Explicit draft notation: unlike /commands, ordinary slashes never become references. */
const references = /〔✦([\p{L}\p{N}._:-]+)(?:@([^〔〕\r\n]+))?〕/gu;

export function inlineSkill(name: string, source?: string) {
  return source ? `〔✦${name}@${source}〕` : `〔✦${name}〕`;
}

export function skillRanges(text: string) {
  if (!text.includes('〔✦')) return [];
  return Array.from(text.matchAll(references), match => ({
    name: match[1], source: match[2], from: match.index!, to: match.index! + match[0].length,
  }));
}

export function skillLabelText(text: string) {
  return text.replace(references, '$1');
}

export function compactSkillText(text: string) {
  return text.replace(references, '〔✦$1〕');
}

export function skillSourcePath(source: string) {
  // The project scope belongs to the reference, never the displayed path.
  return source.replace(/^project:[^/]+\//, './')
    .replaceAll('%E3%80%94', '〔').replaceAll('%E3%80%95', '〕').replaceAll('%25', '%');
}

export function skillDocumentPath(source: string) {
  return skillSourcePath(source) + '/SKILL.md';
}

/** The textarea and its mirror share compact offsets. Only the draft owns source paths. */
export function skillEditorValue(input: string) {
  let hidden = 0;
  const ranges = skillRanges(input).map(({ name, source, from, to }) => {
    const start = from - hidden;
    if (source) hidden += source.length + 1;
    return { name, source, from: start, to: to - hidden, rawTo: to };
  });
  const text = hidden ? compactSkillText(input) : input;
  function offsetDelta(at: number, edge: 'to' | 'rawTo') {
    for (let i = ranges.length - 1; i >= 0; i--) {
      const range = ranges[i];
      if (range[edge] <= at) return range.rawTo - range.to;
    }
    return 0;
  }
  const rawOffset = (at: number) => at + offsetDelta(at, 'to');
  const displayOffset = (at: number) => at - offsetDelta(at, 'rawTo');
  function edit(next: string, caret: number) {
    if (!ranges.length && !next.includes('〔✦')) return { input: next, caret };
    // Anchor the unchanged suffix at the post-edit caret. Matching names alone
    // cannot tell which of two adjacent, identically labelled chips was deleted.
    let suffix = Math.min(next.length - caret, text.length);
    if (!text.endsWith(next.slice(caret))) suffix = 0;
    const limit = Math.min(caret, text.length - suffix);
    let start = next.startsWith(text.slice(0, limit)) ? limit : 0;
    while (start < limit && text[start] === next[start]) start++;
    const partial = ranges.find(r => r.from < start && start < r.to);
    if (partial) start = partial.from;
    const end = text.length - suffix;
    const inserted = next.slice(start, next.length - suffix);
    const before = input.slice(0, rawOffset(start));
    const after = input.slice(rawOffset(end));
    if (!inserted.includes('〔✦')) return { input: before + inserted + after, caret };
    const kept = ranges.filter(r => r.to <= start || r.from >= end);
    const seen = new Set(kept.map(r => inlineSkill(r.name, r.source)));
    const sourced = new Set([...kept, ...skillRanges(inserted)].filter(r => r.source).map(r => r.name));
    let position = caret;
    const change = inserted.replace(references, (token, name, source, index) => {
      const duplicate = seen.has(token) || (!source && sourced.has(name));
      seen.add(token);
      if (start + index < caret) {
        if (duplicate) position -= token.length;
        else if (source) position -= source.length + 1;
      }
      return duplicate ? '' : token;
    });
    return { input: before + change + after, caret: position };
  }
  return { text, ranges, rawOffset, displayOffset, edit };
}

type SkillIdentity = { name: string; source?: string };
const SKILL_HISTORY_LIMIT = 64;

// Native history owns the text, selection and typing groups. Only store ordered
// chip identities when they change, so an undo can expand identical labels.
export function createSkillEditHistory() {
  const undo: SkillIdentity[][] = [];
  const redo: SkillIdentity[][] = [];
  const reset = () => { undo.length = redo.length = 0; };
  function edit(editor: ReturnType<typeof skillEditorValue>, value: string, caret: number, inputType: string) {
    const current = editor.ranges;
    const history = inputType === 'historyUndo' || inputType === 'historyRedo';
    if (history) {
      const from = inputType === 'historyUndo' ? undo : redo;
      const to = from === undo ? redo : undo;
      const target = skillRanges(value);
      const matches = (items: SkillIdentity[]) => items.length === target.length && items.every((item, i) =>
        item.name === target[i].name && (!target[i].source || target[i].source === item.source));
      let restored: SkillIdentity[] = current;
      if (!matches(current)) {
        const previous = from.at(-1);
        if (!previous || !matches(previous)) {
          reset();
          return editor.edit(value, caret);
        }
        to.push(current.map(({ name, source }) => ({ name, source })));
        restored = from.pop()!;
      }
      let index = 0;
      const input = value.replace(references, () => {
        const { name, source } = restored[index++];
        return inlineSkill(name, source);
      });
      return { input, caret };
    }

    const next = editor.edit(value, caret);
    redo.length = 0;
    if (!current.length && !next.input.includes('〔✦')) return next;
    const after = skillRanges(next.input);
    if (current.length !== after.length || current.some((item, i) =>
      item.name !== after[i].name || item.source !== after[i].source)) {
      undo.push(current.map(({ name, source }) => ({ name, source })));
      if (undo.length > SKILL_HISTORY_LIMIT) undo.shift();
    }
    return next;
  }
  return { edit, reset };
}

export function insertSkill(text: string, from: number, to: number, name: string, source?: string) {
  const inserted = inlineSkill(name, source);
  const existing = text.indexOf(inserted);
  if (existing >= 0) return { input: text, caret: existing + inserted.length };
  // Selecting a source resolves an unqualified reference in place.
  const bare = inlineSkill(name);
  const unresolved = source ? text.indexOf(bare) : -1;
  if (unresolved >= 0) return { input: text.replace(bare, () => inserted), caret: unresolved + inserted.length };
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
  return { input: text.slice(0, from) + inserted + text.slice(to), caret: from + inserted.length };
}

export function unavailableSkill(text: string, available: readonly { name: string; skillSource?: string }[]) {
  if (!text.includes('〔✦')) return undefined;
  const sources = new Map<string, Set<string | undefined>>();
  for (const item of available) {
    let choices = sources.get(item.name);
    if (!choices) sources.set(item.name, choices = new Set());
    choices.add(item.skillSource);
  }
  for (const { name, source } of skillRanges(text)) {
    const choices = sources.get(name);
    if (source ? !choices?.has(source) : choices?.size !== 1) return name;
  }
}
