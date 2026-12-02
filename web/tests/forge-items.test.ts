import { describe, expect, it } from 'vitest';
import i18n from 'i18next';
import { forgeItemKey, forgeItemsPrefillMarkdown, pluginForgeAssets, pluginForgeItems, pruneForgeSelection, profileForgeEntry, skillForgeEntry, pluginForgeEntry, type ForgeSelectionEntry } from '@/lib/forge-items';
import type { InstalledPluginVm, ForgeSourceItemVm, ForgeSourceSummaryVm, ProfileVm, SkillMetaVm } from '@/types';

const t = i18n.t.bind(i18n);

const plugin: InstalledPluginVm = {
  providerId: 'claude-acp', provenance: 'host-inventory',
  name: 'deploy-tools',
  displayName: 'Deploy Tools',
  description: 'Deployment tooling',
  version: '1.2.0',
  pluginId: 'fixture-install', source: 'global',
  assets: [
    { assetId: 'fixture-skill', kind: 'skill', importable: true, name: 'deploy', description: 'Run a deployment' },
    { assetId: 'fixture-command', kind: 'command', importable: false, name: 'release', description: 'Cut a release' },
    { assetId: 'fixture-inline', kind: 'command', importable: false, name: 'about', description: 'About' },
    { assetId: 'fixture-agent', kind: 'agent', importable: true, name: 'reviewer', description: 'Reviews changes' },
  ],
};

describe('pluginForgeAssets', () => {
  it('retains the listed ID without requiring an asset path or inline body', () => {
    const listed = { ...plugin, assets: [{ kind: 'command' as const, importable: false, name: 'fixture', description: '', assetId: 'fixture-id' }] };
    expect(pluginForgeItems(listed)[0]).toEqual({ catalog: 'plugin', source: 'global', assetId: 'fixture-id' });
  });
  it('projects only the selector for every asset kind', () => {
    expect(pluginForgeItems(plugin)).toEqual(plugin.assets.map(({assetId}) => ({assetId, catalog: 'plugin', source: 'global'})));
    // 展示描述随素材一起返回。
    expect(pluginForgeAssets(plugin).map((entry) => entry.description)).toEqual(['Run a deployment', 'Cut a release', 'About', 'Reviews changes']);
  });

  it('preserves the project scope', () => {
    expect(pluginForgeItems({ ...plugin, source: 'project' })[0].source).toBe('project');
  });
});

describe('forgeItemKey', () => {
  it('keys the inventory reference by catalog, scope and stable ID', () => {
    const skill: ForgeSourceItemVm = { catalog: 'skill', source: 'project', assetId: 'fixture-id' };
    expect(forgeItemKey(skill)).not.toBe(forgeItemKey({ ...skill, assetId: 'fixture-other' }));
    expect(forgeItemKey(skill)).not.toBe(forgeItemKey({ ...skill, source: 'global' }));
    expect(forgeItemKey(skill)).not.toBe(forgeItemKey({ ...skill, catalog: 'plugin' }));
  });
});

describe('pruneForgeSelection', () => {
  const role = { id: 'role-1', scope: 'user' as const, name: 'Reviewer' } as const;
  const profile: ProfileVm = { id: 'role-1', name: 'Reviewer', scope: 'user', isBuiltIn: false,
    summary: '', content: '', dynamicTemplate: false, createdAt: '', updatedAt: '', path: '' };
  const skill = (name: string): SkillMetaVm => ({ assetId: 'skill-a', name, source: 'global', description: '',
    directoryPath: '/fixture', agentSource: '.maling', syncedAgentTypes: [], loadWarnings: [] });
  const plugin = { pluginId: 'tools', providerId: 'workbuddy', source: 'global' as const, name: 'Tools', displayName: 'Tools' };
  const pluginAsset = { assetId: 'command-a', name: 'Publish', kind: 'command' as const, importable: false };

  it('refreshes display fields only inside the refreshed scope and keeps every other scope untouched', () => {
    // 三类已选：role(改名前) + skill(将改名) + plugin(将失踪)。
    const selected = new Map<string, ForgeSelectionEntry>([
      ['profile:global:role-1', profileForgeEntry({ ...profile, name: 'Old Name' })],
      ['skill:global:skill-a', skillForgeEntry(skill('Verify'), '.maling')],
      ['plugin:global:command-a', pluginForgeEntry(plugin, pluginAsset)],
    ]);
    const roleEntry = selected.get('profile:global:role-1')!;
    const skillEntry = selected.get('skill:global:skill-a')!;

    // 只刷新 skill 域：改名后的列表。
    const next = pruneForgeSelection(selected, item => item.catalog === 'skill', [skillForgeEntry(skill('Renamed'), '.maling')]);

    // role 在刷新域外：原样保留且 identity 不变。
    expect(next.get('profile:global:role-1')).toBe(roleEntry);
    // skill 在域内且仍在清单：展示字段更新为新名。
    expect(next.get('skill:global:skill-a')).toMatchObject({ name: 'Renamed' });
    expect(next.get('skill:global:skill-a')).not.toBe(skillEntry);
    // plugin 不属于 skill 域：即使本次清单没有它也原样保留。
    expect(next.get('plugin:global:command-a')).toBeDefined();
    expect([...next.keys()]).toEqual([...selected.keys()]);
  });

  it('removes an in-scope entry only when it disappears from that scope’s successful read', () => {
    const selected = new Map<string, ForgeSelectionEntry>([
      ['profile:global:role-1', profileForgeEntry(profile)],
      ['skill:global:skill-a', skillForgeEntry(skill('Verify'))],
    ]);
    // 只刷新 role 域且清单为空：role 被移除，skill 原样保留。
    const next = pruneForgeSelection(selected, item => item.catalog === 'profile', []);
    expect([...next.keys()]).toEqual(['skill:global:skill-a']);
    expect(next.get('skill:global:skill-a')).toBe(selected.get('skill:global:skill-a'));
  });

  it('keeps the same map identity when nothing changed', () => {
    const selected = new Map<string, ForgeSelectionEntry>([
      ['profile:global:role-1', profileForgeEntry(profile)],
    ]);
    const next = pruneForgeSelection(selected, item => item.catalog === 'profile', [profileForgeEntry(profile)]);
    expect(next).toBe(selected);
  });
});

describe('forgeItemsPrefillMarkdown', () => {
  it('lists each selected item with its kind, scope, origin and description', () => {
    const items: ForgeSourceSummaryVm[] = [
      { name: 'code-review', source: 'project', kind: 'skill', origin: null, description: '审查代码变更' },
      { name: 'release', source: 'global', kind: 'command', origin: 'claude-acp · plugin deploy-tools', description: '' },
    ];
    expect(forgeItemsPrefillMarkdown(t, items)).toBe([
      '- **code-review**（skill · 项目）：审查代码变更',
      '- **release**（command · 全局 · claude-acp · plugin deploy-tools）',
    ].join('\n'));
  });

  it('renders an empty list as an empty body', () => {
    expect(forgeItemsPrefillMarkdown(t, [])).toBe('');
  });
});
