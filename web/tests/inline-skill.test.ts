import { expect, it } from 'vitest';
import { inlineSkill, insertSkill, skillRanges, unavailableSkill } from '@/lib/inline-skill';
import { buildSlashCatalog, composerShortcutKey, flattenSlashCatalog, leadingNativeCommand, matchComposerMenuQueryAt } from '@/lib/slash-command';
import { acpComposerDraftToPromptSubmission, queuedPromptToAcpComposerDraft } from '@/lib/acp-composer-draft';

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
  expect(matchComposerMenuQueryAt('/re',3)).toEqual({trigger:'/',query:'re'});
  const text = inlineSkill('a');
  expect(insertSkill(text,2,2,'b').input).toBe(text+inlineSkill('b'));
});

it('keeps a native slash command when a local skill has the same name', () => {
  const native = { name: 'review', description: 'Agent review' };
  const local = { name: 'review', description: 'Local review' };
  const items = flattenSlashCatalog(buildSlashCatalog('', [], [native], [local]));
  expect(leadingNativeCommand('/review foo', items, null)?.item.description).toBe('Agent review');
  expect(items).toHaveLength(1);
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
