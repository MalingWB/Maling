import { expect, it } from 'vitest';
import { createSkillEditHistory, inlineSkill, insertSkill, skillDocumentPath, skillEditorValue, skillRanges, unavailableSkill } from '@/lib/inline-skill';
import { buildSlashCatalog, composerShortcutKey, flattenSlashCatalog, leadingNativeCommand, matchComposerMenuQueryAt } from '@/lib/slash-command';
import { acpComposerDraftToPromptSubmission, queuedPromptToAcpComposerDraft } from '@/lib/acp-composer-draft';

it('keeps project identity through undo and queue restore while showing only the document path', () => {
  const a = { name: 'review', skillSource: 'project:a/.claude/skills/review' };
  const b = { ...a, skillSource: 'project:b/.claude/skills/review' };
  const original = inlineSkill(a.name, a.skillSource) + ' trailing';
  const history = createSkillEditHistory();
  const editor = skillEditorValue(original);
  const overwritten = history.edit(editor, 'x', 1, 'insertText');
  const restored = history.edit(skillEditorValue(overwritten.input), editor.text, editor.text.length, 'historyUndo');
  expect(restored.input).toBe(original);
  const draft = queuedPromptToAcpComposerDraft({ content: restored.input, quotes: [], workspaceFiles: [], attachmentPaths: [] });
  const text = acpComposerDraftToPromptSubmission(draft, null).displayText;
  expect(unavailableSkill(text, [a])).toBeUndefined();
  expect(unavailableSkill(text, [b])).toBe('review');
  expect(skillDocumentPath(a.skillSource)).toBe('./.claude/skills/review/SKILL.md');
  expect(skillDocumentPath(b.skillSource)).toBe(skillDocumentPath(a.skillSource));
});

it('allows a skill only once per message without replacing selected prose', () => {
  const text = 'keep ' + inlineSkill('review');
  expect(insertSkill(text, 0, 4, 'review').input).toBe(text);
  expect(insertSkill('', 0, 0, 'review').input).toBe(inlineSkill('review'));
});

it('maps compact labels to the right source when editing between two identical names', () => {
  const a = inlineSkill('review', './.claude/skills/a');
  const b = inlineSkill('review', '~/.claude/skills/b');
  const label = inlineSkill('review');
  const editor = skillEditorValue(a + b);
  expect(editor.text).toBe(label + label);
  expect(editor.rawOffset(label.length)).toBe(a.length);
  expect(editor.displayOffset(a.length)).toBe(label.length);
  expect(editor.edit(label + '中文' + label, label.length + 2).input).toBe(a + '中文' + b);
  expect(editor.edit(label, 0).input).toBe(b);
  expect(editor.edit(label, label.length).input).toBe(a);
  expect(editor.edit(b + label + label, b.length).input).toBe(a + b);
  expect(skillEditorValue('').edit(a + label + b, (a + label + b).length).input).toBe(a + b);
  expect(skillDocumentPath('./skills/50%25%E3%80%94a%E3%80%95')).toBe('./skills/50%〔a〕/SKILL.md');
  expect(insertSkill(label, 0, 0, 'review', './.claude/skills/a').input).toBe(a);
});

it('distinguishes same-name skill sources in the menu, draft and restored submission', () => {
  const skills = ['./.claude/skills/aaa', '~/.claude/skills/zzz'].map(skillSource => ({
    name: 'review', description: 'Review', skillSource,
  }));
  const choices = flattenSlashCatalog(buildSlashCatalog('', [], [], skills));
  expect(new Set(choices.map(item => item.id)).size).toBe(2);
  const text = '〔✦review@./.claude/skills/aaa〕〔✦review@~/.claude/skills/zzz〕';
  expect(skillRanges(text)).toHaveLength(2);
  expect(unavailableSkill(text, skills)).toBeUndefined();
  expect(unavailableSkill(text, skills.slice(0, 1))).toBe('review');
  expect(unavailableSkill('〔✦review〕', skills)).toBe('review');
  const draft = queuedPromptToAcpComposerDraft({content:text,quotes:[],workspaceFiles:[],attachmentPaths:[]});
  expect(acpComposerDraftToPromptSubmission(draft, null).displayText).toBe(text);
});

it('preserves both sides of the caret and transmits two references alongside one role', () => {
  const first = insertSkill('先检查再继续', 3, 3, 'review');
  const {input, caret} = insertSkill(first.input, first.caret, first.caret, 'plan');
  expect(input.slice(caret)).toBe('再继续');
  expect(skillRanges(input).map(r => r.name)).toEqual(['review','plan']);
  expect(unavailableSkill(input, [{name:'plan'}])).toBe('review');
  const role = { profileId:'a', name:'审阅', content:'角色正文' };
  const restored = queuedPromptToAcpComposerDraft({content:input, role, quotes:[], workspaceFiles:[], attachmentPaths:[]});
  expect(acpComposerDraftToPromptSubmission(restored,null)).toMatchObject({displayText:input,role});
  expect(acpComposerDraftToPromptSubmission({...restored,role:null},role)).not.toHaveProperty('role');
});
it('only opens slash suggestions at the beginning, and never splits an existing reference', () => {
  for (const s of ['A/B','路径 /review','第一行\n/review']) expect(matchComposerMenuQueryAt(s,s.length)).toBeNull();
  expect(matchComposerMenuQueryAt('/re',3)).toMatchObject({trigger:'/',query:'re'});
  const text = inlineSkill('a');
  expect(insertSkill(text,2,2,'b').input).toBe(text+inlineSkill('b'));
});

it('keeps a native slash command when a local skill has the same name', () => {
  const native = { name: 'review', description: 'Agent review' };
  const local = { name: 'review', description: 'Local review' };
  const items = flattenSlashCatalog(buildSlashCatalog('', [], [native], [local]));
  expect(leadingNativeCommand('/review foo', items, null)?.item.description).toBe('Agent review');
  expect(items.map(item => item.kind)).toEqual(['command', 'skill']);
});

it('does not advertise unsupported skills or roles in the input hint', () => {
  const native = {name:'compact', description:'Native'};
  const skill = {name:'review', description:'Review'};
  const role = {id:'id', name:'Dev', summary:'Dev', content:'Dev'};
  expect(composerShortcutKey(buildSlashCatalog('', [], [native]))).toBe('acp.mentionFilesOnly');
  expect(composerShortcutKey(buildSlashCatalog('', [], [skill], [skill]))).toBe('acp.shortcuts');
  expect(composerShortcutKey(buildSlashCatalog('', [role], [native]))).toBe('acp.mentionFilesAndRoles');
  expect(composerShortcutKey(buildSlashCatalog('', [role], [skill], [skill]))).toBe('acp.shortcutsWithRole');
});
