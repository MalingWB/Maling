import type { TFunction } from 'i18next';
import type { InstalledPluginVm, ForgeSourceItemVm, ForgeSourceSummaryVm, ProfileVm, SkillMetaVm, InstalledPluginAssetVm } from '../types';

export type ForgeSelectionEntry = {
  item: ForgeSourceItemVm;
  name: string;
  kind: 'role' | 'skill' | 'command' | 'agent';
  /** 可辨识的来源（项目名/插件宿主），仅用于清单核对展示。 */
  origin?: string;
};

export const MAX_FORGE_ITEMS = 32;

export function profileForgeItem(profile: Pick<ProfileVm, 'id' | 'scope' | 'name'>): ForgeSourceItemVm {
  return { catalog: 'profile', source: profile.scope === 'built-in' ? 'built-in' : 'global', assetId: profile.id };
}

export function profileForgeEntry(profile: Pick<ProfileVm, 'id' | 'scope' | 'name'>): ForgeSelectionEntry {
  return { item: profileForgeItem(profile), name: profile.name, kind: 'role' };
}

export function skillForgeItem(skill: SkillMetaVm): ForgeSourceItemVm {
  return { catalog: 'skill', source: skill.source, assetId: skill.assetId };
}

/** Skill 素材条目：origin 为项目名或宿主标识（全局 Skill 的 agentSource）。 */
export function skillForgeEntry(skill: SkillMetaVm, origin?: string): ForgeSelectionEntry {
  return { item: skillForgeItem(skill), name: skill.name, kind: 'skill', origin };
}

/** plugin 素材条目：origin 为插件宿主展示名，同名素材跨插件可辨识。 */
export function pluginForgeEntry(plugin: Pick<InstalledPluginVm, 'source' | 'name' | 'displayName'>, asset: Pick<InstalledPluginAssetVm, 'assetId' | 'name' | 'kind'>): ForgeSelectionEntry {
  return {
    item: { catalog: 'plugin', source: plugin.source, assetId: asset.assetId },
    name: asset.name,
    kind: asset.kind,
    origin: plugin.displayName || plugin.name,
  };
}

export function forgeItemKey(item: ForgeSourceItemVm): string {
  return `${item.catalog}:${item.source}:${item.assetId}`;
}

/**
 * 清单条目按稳定 key 核对：刷新域内的已选项若不在本次成功读取的清单中
 * （过期勾选）整组移除；域外已选项原样保留。仍在清单中的已选项按最新读取
 * 刷新展示字段（角色/Skill 改名后摘要同步新名）；展示字段未变化时保留原
 * entry（Map identity 稳定，避免无谓重渲染）。顺序一律保持原选择顺序。
 */
export function pruneForgeSelection(selected: Map<string, ForgeSelectionEntry>, inScope: (item: ForgeSourceItemVm) => boolean, listed: ForgeSelectionEntry[]) {
  if (!selected.size) return selected;
  const listedByKey = new Map(listed.map(entry => [forgeItemKey(entry.item), entry] as const));
  const kept = new Map<string, ForgeSelectionEntry>();
  let changed = false;
  for (const [key, entry] of selected) {
    if (!inScope(entry.item)) { kept.set(key, entry); continue; }
    const fresh = listedByKey.get(key);
    if (!fresh) { changed = true; continue; }
    const sameDisplay = fresh.name === entry.name && fresh.kind === entry.kind && fresh.origin === entry.origin;
    kept.set(key, sameDisplay ? entry : fresh);
    if (!sameDisplay) changed = true;
  }
  return changed ? kept : selected;
}

export function pluginForgeAssets(plugin: InstalledPluginVm) {
  return plugin.assets.map(({ assetId, name, kind, description }) => ({
    item: { catalog: 'plugin' as const, source: plugin.source, assetId },
    name, kind, description,
  }));
}

export function pluginForgeItems(plugin: InstalledPluginVm): ForgeSourceItemVm[] {
  return pluginForgeAssets(plugin).map((entry) => entry.item);
}

/**
 * 铸造素材清单 → composer 预填正文（入口 B/C）。
 *
 * 后端只返回结构化摘要（名称、种类、来源、描述），预填文案由前端按界面语言拼装。
 * 用户可以直接编辑这段正文；素材全文由后端在发送时注入首条 prompt 的隐藏区段。
 */
export function forgeItemsPrefillMarkdown(t: TFunction, items: ForgeSourceSummaryVm[]): string {
  return items
    .map((item) => {
      const origin = item.origin?.trim();
      const source = [
        t(`forge.itemsPrefill.kind.${item.kind}`),
        t(`forge.itemsPrefill.scope.${item.source}`),
        ...(origin ? [origin] : []),
      ].join(' · ');
      const description = item.description.trim();
      return `- **${item.name}**（${source}）${description ? `：${description}` : ''}`;
    })
    .join('\n');
}
