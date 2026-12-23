import type { TFunction } from 'i18next';
import type { InstalledPluginVm, ForgeSourceItemVm, ForgeSourceSummaryVm, ProfileVm, SkillMetaVm, InstalledPluginAssetVm } from '../types';

type PackageItem = Extract<ForgeSourceItemVm, { catalog: 'pluginPackage' }>;
type SingleItem = Exclude<ForgeSourceItemVm, PackageItem>;
export type ForgeSelectionEntry = {
  name: string;
  /** 可辨识的来源（项目名/插件宿主），仅用于清单核对展示。 */
  origin?: string;
} & (
  | { kind: 'pluginPackage'; item: PackageItem; total: number }
  | { kind: 'role' | InstalledPluginAssetVm['kind']; item: SingleItem; packageKey?: string }
);
type Selection = Map<string, ForgeSelectionEntry>;

export const MAX_FORGE_ITEMS = 32;

export function profileForgeItem(profile: Pick<ProfileVm, 'id' | 'scope' | 'name'>): SingleItem {
  return { catalog: 'profile', source: profile.scope === 'built-in' ? 'built-in' : 'global', assetId: profile.id };
}

export function profileForgeEntry(profile: Pick<ProfileVm, 'id' | 'scope' | 'name'>): ForgeSelectionEntry {
  return { item: profileForgeItem(profile), name: profile.name, kind: 'role' };
}

export function skillForgeItem(skill: SkillMetaVm): SingleItem {
  return { catalog: 'skill', source: skill.source, assetId: skill.assetId };
}

/** Skill 素材条目：origin 为项目名或宿主标识（全局 Skill 的 agentSource）。 */
export function skillForgeEntry(skill: SkillMetaVm, origin?: string): ForgeSelectionEntry {
  return { item: skillForgeItem(skill), name: skill.name, kind: 'skill', origin };
}

function packageKey(plugin: Pick<InstalledPluginVm, 'source' | 'pluginId'>) {
  return `pluginPackage:${plugin.source}:${plugin.pluginId}`;
}

/** plugin 素材条目：packageKey 仅用于 UI 归并，不写入单项 locator。 */
export function pluginForgeEntry(plugin: Pick<InstalledPluginVm, 'source' | 'pluginId' | 'name' | 'displayName'>, asset: Pick<InstalledPluginAssetVm, 'assetId' | 'name' | 'kind'>): ForgeSelectionEntry {
  return {
    item: { catalog: 'plugin', source: plugin.source, assetId: asset.assetId },
    name: asset.name,
    kind: asset.kind,
    origin: plugin.displayName || plugin.name,
    packageKey: packageKey(plugin),
  };
}

export function pluginPackageEntry(plugin: InstalledPluginVm, origin: string): ForgeSelectionEntry {
  return {
    item: { catalog: 'pluginPackage', source: plugin.source, pluginId: plugin.pluginId, excludedAssetIds: [] },
    kind: 'pluginPackage', name: plugin.displayName || plugin.name, origin, total: plugin.assets.length,
  };
}

export function forgeItemKey(item: ForgeSourceItemVm): string {
  return item.catalog === 'pluginPackage' ? packageKey(item) : `${item.catalog}:${item.source}:${item.assetId}`;
}

/** 卡片只查询有限的选择和排除项；不展开清单，不遍历折叠的子项。 */
export function pluginSelectionState(selected: Selection, plugin: InstalledPluginVm) {
  const key = packageKey(plugin);
  const entry = selected.get(key);
  if (entry?.kind === 'pluginPackage') {
    const excluded = new Set(entry.item.excludedAssetIds);
    return { count: plugin.assets.length - excluded.size, includes: (id: string) => !excluded.has(id) };
  }
  const included = new Set<string>();
  for (const child of selected.values()) {
    if (child.kind !== 'pluginPackage' && child.packageKey === key) included.add(child.item.assetId);
  }
  return { count: included.size, includes: (id: string) => included.has(id) };
}

/** 整包和同一安装的单选互斥。先归并、再计上限；超限不丢任何已有选择。 */
export function toggleForgeSelection(selected: Selection, entry: ForgeSelectionEntry): Selection | null {
  const key = forgeItemKey(entry.item);
  const next = new Map(selected);
  if (entry.kind === 'pluginPackage') {
    const current = selected.get(key);
    if (current?.kind === 'pluginPackage' && !current.item.excludedAssetIds.length) {
      next.delete(key);
    } else {
      for (const [id, child] of selected) {
        if (child.kind !== 'pluginPackage' && child.packageKey === key) next.delete(id);
      }
      if (selected.size - next.size < entry.total) next.set(key, entry);
    }
  } else {
    const parent = entry.packageKey ? selected.get(entry.packageKey) : undefined;
    if (parent?.kind === 'pluginPackage') {
      const excluded = new Set(parent.item.excludedAssetIds);
      if (!excluded.delete(entry.item.assetId)) excluded.add(entry.item.assetId);
      const parentKey = forgeItemKey(parent.item);
      if (excluded.size === parent.total) next.delete(parentKey);
      else next.set(parentKey, { ...parent, item: { ...parent.item, excludedAssetIds: [...excluded] } });
    } else if (!next.delete(key)) next.set(key, entry);
  }
  return next.size <= MAX_FORGE_ITEMS ? next : null;
}

/** 同一安装的排除项或入选数量变化也会使正在等待的生成意图失效。 */
export function sameForgeSelection(before: Selection, after: Selection): boolean {
  if (before === after) return true;
  if (before.size !== after.size) return false;
  const current = after.entries();
  for (const [key, entry] of before) {
    const pair = current.next().value;
    if (!pair || pair[0] !== key) return false;
    const fresh = pair[1];
    if (entry.kind === 'pluginPackage') {
      if (fresh.kind !== 'pluginPackage' || entry.total !== fresh.total) return false;
      const excluded = fresh.item.excludedAssetIds;
      if (entry.item.excludedAssetIds.length !== excluded.length || entry.item.excludedAssetIds.some((id, i) => id !== excluded[i])) return false;
    }
  }
  return true;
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

/** 仅在成功读取后核对已选择的包及单项。不能把失效的排除项静默改成全选。 */
export function reconcilePluginSelection(selected: Selection, plugins: InstalledPluginVm[]) {
  const next = new Map(selected);
  const byKey = new Map<string, InstalledPluginVm>();
  const children = new Map<string, Map<string, InstalledPluginAssetVm>>();
  if (selected.size) {
    for (const plugin of plugins) {
      if (!plugin.unavailable && plugin.assets.length) byKey.set(packageKey(plugin), plugin);
    }
  }
  let changed = false;
  let invalidPackage = false;
  for (const [key, entry] of selected) {
    const owner = entry.kind === 'pluginPackage' ? key : entry.packageKey;
    if (!owner) continue;
    const plugin = byKey.get(owner);
    if (plugin && entry.kind === 'pluginPackage') {
      const missing = new Set(entry.item.excludedAssetIds);
      for (const asset of plugin.assets) {
        if (!missing.size) break;
        missing.delete(asset.assetId);
      }
      if (!missing.size && entry.item.excludedAssetIds.length < plugin.assets.length) {
        const name = plugin.displayName || plugin.name;
        if (entry.name !== name || entry.total !== plugin.assets.length) {
          next.set(key, { ...entry, name, total: plugin.assets.length });
          changed = true;
        }
        continue;
      }
    } else if (plugin && entry.kind !== 'pluginPackage') {
      let assets = children.get(owner);
      if (!assets) {
        assets = new Map(plugin.assets.map(a => [a.assetId, a]));
        children.set(owner, assets);
      }
      const asset = assets.get(entry.item.assetId);
      if (asset) {
        if (asset.name !== entry.name || asset.kind !== entry.kind || entry.origin !== (plugin.displayName || plugin.name)) {
          next.set(key, pluginForgeEntry(plugin, asset));
          changed = true;
        }
        continue;
      }
    }
    next.delete(key);
    changed = true;
    invalidPackage ||= entry.kind === 'pluginPackage';
  }
  return { entries: changed ? next : selected, invalidPackage };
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
        ...(item.kind === 'pluginPackage' && item.assetCount != null ? [t('plugin.assetCount', { count: item.assetCount })] : []),
        t(`forge.itemsPrefill.scope.${item.source}`),
        ...(origin ? [origin] : []),
      ].join(' · ');
      const description = item.description.trim();
      return `- **${item.name}**（${source}）${description ? `：${description}` : ''}`;
    })
    .join('\n');
}
