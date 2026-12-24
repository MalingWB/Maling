//! Claude Code plugin 发现：把已安装 plugin 的 skill / command / agent 作为
//! 工作流铸造的素材来源。
//!
//! 只读扫描，不修改 `~/.claude` 下任何文件。发现来源：
//! - `<plugins 根>/installed_plugins.json` 记录的每个安装（取其 `installPath`）；
//! - `<plugins 根>/synced/` 下从 claude.ai 同步的 plugin（按标准布局识别根目录）；
//! - skills 目录 plugin：`~/.claude/skills/*/` 与项目 `.claude/skills/*/` 下带
//!   `.claude-plugin/plugin.json` 的目录。
//!
//! plugin 根内的组件按官方标准布局解析，并遵循清单声明：`skills` 在默认目录
//! 之外追加，`commands` / `agents` 替换默认目录；声明在 plugin 根之外的路径
//! 一律忽略。hooks 与 MCP server 不是流程素材，只上报是否存在。

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Component, Path},
};

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use serde_json::Value;

use super::SkillSource;
mod buddy;
pub(crate) use buddy::{open_canonical_dir, resolve_plugin_materials};
mod buddy_support;
mod workbuddy_desktop;
pub use buddy::{
    forget_workbuddy_directory, list_plugin_inventory, resolve_plugin_assets,
    select_workbuddy_directory, workbuddy_source,
};
pub use workbuddy_desktop::scan_workbuddy_desktop;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginProvenance {
    HostInventory,
    ManualDirectory,
    DesktopBundled,
    DesktopRegistry,
}

/// Claude Code 官方的 plugins 根目录覆盖变量。
pub const CLAUDE_PLUGIN_CACHE_DIR_ENV: &str = "CLAUDE_CODE_PLUGIN_CACHE_DIR";

const INSTALLED_PLUGINS_FILE: &str = "installed_plugins.json";
const SYNCED_DIR: &str = "synced";
const MANIFEST_DIR: &str = ".claude-plugin";
const MANIFEST_FILE: &str = "plugin.json";
const SKILL_FILE: &str = "SKILL.md";
/// synced/ 的目录布局没有公开约定，按标准布局在有限深度内识别 plugin 根。
const SYNCED_SEARCH_MAX_DEPTH: usize = 4;
const RECURSIVE_SCAN_MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClaudePluginAssetKind {
    Skill,
    Command,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportBlockerCode {
    UnsupportedDirectory,
    UnsupportedFile,
    HiddenEntry,
    SpecialEntry,
    DepthLimit,
    FileSizeLimit,
    BundleSizeLimit,
    FileCountLimit,
    InspectionIncomplete,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportBlocker {
    pub code: ImportBlockerCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePluginAsset {
    pub asset_id: String,
    /// Manifest key or directory/file locator, never a display-only frontmatter name.
    #[serde(skip)]
    pub(crate) reference_name: String,
    pub kind: ClaudePluginAssetKind,
    pub importable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_blocker: Option<ImportBlocker>,
    #[serde(skip)]
    support_revision: Option<blake3::Hash>,
    pub name: String,
    pub description: String,
    /// 文件型素材：skill 为其所在目录，command / agent 为 Markdown 文件。
    #[serde(skip)]
    pub path: Option<String>,
    /// 正文只用于独立包详情、选中导入或发送；列表仅保留定位信息。
    #[serde(skip)]
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPlugin {
    pub provenance: PluginProvenance,
    pub can_forget: bool,
    pub unavailable: bool,
    pub provider_id: &'static str,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub version: String,
    pub plugin_id: String,
    #[serde(skip)]
    pub install_path: String,
    /// 已验证归属的 project/local 安装及项目 `.claude/skills/` 属于项目。
    pub source: SkillSource,
    pub assets: Vec<ClaudePluginAsset>,
    /// Send-only projection. Never retain launcher arguments, credentials or environment.
    #[serde(skip)]
    pub(crate) material_manifest: Option<MaterialManifest>,
    pub has_hooks: bool,
    pub has_mcp_servers: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct MaterialManifest {
    pub(crate) aliases: bool,
    pub(crate) mcp_servers: Vec<String>,
    pub(crate) cli: Vec<String>,
    pub(crate) inline: Option<InlineLookup>,
}

/// Only the current installation can hold a parsed manifest, and only if an
/// unselected inline command was actually followed. Never mix revisions.
#[derive(Debug, Clone)]
pub(crate) struct InlineLookup {
    root: Utf8PathBuf,
    revision: blake3::Hash,
    commands: Option<Value>,
}

impl InlineLookup {
    pub(crate) fn content(&mut self, name: &str) -> Option<&str> {
        if self.commands.is_none() {
            let ClaudeManifest::Declared(mut manifest, hash) = read_manifest(&self.root)? else {
                return None;
            };
            if self.revision != hash {
                return None;
            }
            self.commands = Some(manifest.get_mut("commands")?.take());
        }
        self.commands.as_ref()?.get(name)?.get("content")?.as_str()
    }
}

fn material_manifest(
    selection: Option<&AssetSelection<'_>>,
    manifest: Option<&Value>,
) -> Option<MaterialManifest> {
    if !selection.is_some_and(AssetSelection::send) {
        return None;
    }
    let manifest = manifest?;
    let budget = selection?.budget()?;
    let copy_name = |name: &str| {
        // Reserve before cloning: installed packages are collected before discovery runs.
        if !budget.index_entry()
            || name.len() > crate::workflow_dependency::discovery::MAX_REFERENCE_BYTES
            || !budget.reserve_bytes(name.len() as u64)
        {
            budget.remaining.set(None);
            return None;
        }
        Some(name.to_owned())
    };
    let names = |field: &str| {
        let max = super::SKILL_BUNDLE_MAX_FILES + 1;
        match manifest.get(field) {
            Some(Value::Object(map)) => map
                .keys()
                .take(max)
                .map_while(|key| copy_name(key))
                .collect(),
            Some(Value::Array(items)) => items
                .iter()
                .take(max)
                .map_while(|v| copy_name(v.as_str().unwrap_or_default()))
                .collect(),
            Some(Value::String(name)) if field == "cli" => copy_name(name).into_iter().collect(),
            Some(_) => copy_name("").into_iter().collect(),
            None => vec![],
        }
    };
    Some(MaterialManifest {
        aliases: manifest.get("commands").is_some_and(Value::is_object),
        mcp_servers: names("mcpServers"),
        cli: names("cli"),
        inline: None,
    })
}

fn installation_id(provider: &str, source: SkillSource, root: &Utf8Path) -> String {
    installation_key(
        provider,
        source,
        &crate::storage::normalize_workspace_path(root),
    )
}

fn installation_key(provider: &str, source: SkillSource, root: &str) -> String {
    blake3::hash(
        &serde_json::to_vec(&(provider, source, root)).expect("installation locator serializes"),
    )
    .to_hex()
    .to_string()
}

/// One request-local budget across providers and scopes. The scanner can skip invalid
/// inventory entries, but a selected package must never succeed with a partial prefix.
pub(crate) struct PackageBudget {
    pub(crate) with_body: bool,
    remaining: std::cell::Cell<Option<u64>>,
    files: std::cell::Cell<usize>,
    indexed: std::cell::Cell<usize>,
}

impl PackageBudget {
    // Index work includes non-matching directory entries and explicit manifest declarations.
    // Only selected or followed files consume the separate 256-file / 8 MiB body budget.
    const MAX_INDEX_ENTRIES: usize = 4096;

    pub(crate) fn index_entry(&self) -> bool {
        if self.indexed.get() >= Self::MAX_INDEX_ENTRIES {
            self.remaining.set(None);
        } else {
            self.indexed.set(self.indexed.get() + 1);
        }
        !self.exceeded()
    }

    pub(crate) fn new(with_body: bool) -> Self {
        Self {
            with_body,
            remaining: std::cell::Cell::new(Some(super::SKILL_BUNDLE_MAX_BUNDLE_BYTES)),
            files: Default::default(),
            indexed: Default::default(),
        }
    }

    pub(crate) fn exceeded(&self) -> bool {
        self.remaining.get().is_none()
    }

    pub(crate) fn charge_file(&self, bytes: u64) -> bool {
        if bytes > super::SKILL_BUNDLE_MAX_FILE_BYTES {
            self.remaining.set(None);
            return false;
        }
        self.charge(bytes)
    }

    pub(crate) fn charge(&self, bytes: u64) -> bool {
        self.files.set(self.files.get() + 1);
        if self.files.get() > super::SKILL_BUNDLE_MAX_FILES {
            self.remaining.set(None);
        }
        self.reserve_bytes(bytes)
    }

    fn reserve_bytes(&self, bytes: u64) -> bool {
        self.remaining
            .set(self.remaining.get().and_then(|n| n.checked_sub(bytes)));
        !self.exceeded()
    }
}

enum MaterialSelection<'a> {
    Assets(BTreeSet<&'a str>),
    Package { excluded: &'a BTreeSet<&'a str> },
}

enum AssetSelection<'a> {
    Ids(BTreeSet<&'a str>),
    /// Retain sibling locators during the same scan, not their file contents. The whole
    /// locator set must be known before resolving an exclusion with several aliases.
    Material {
        selected: MaterialSelection<'a>,
        budget: &'a PackageBudget,
    },
}

impl<'a> AssetSelection<'a> {
    fn ids(&self) -> Option<&BTreeSet<&'a str>> {
        match self {
            Self::Ids(ids)
            | Self::Material {
                selected: MaterialSelection::Assets(ids),
                ..
            } => Some(ids),
            Self::Material {
                selected: MaterialSelection::Package { .. },
                ..
            } => None,
        }
    }

    fn budget(&self) -> Option<&'a PackageBudget> {
        match self {
            Self::Material { budget, .. } => Some(*budget),
            Self::Ids(_) => None,
        }
    }

    fn send(&self) -> bool {
        self.budget().is_some_and(|budget| budget.with_body)
    }

    fn locators_only(&self) -> bool {
        self.send() || self.ids().is_none()
    }

    fn includes(&self, id: &str) -> bool {
        match self {
            Self::Ids(ids)
            | Self::Material {
                selected: MaterialSelection::Assets(ids),
                ..
            } => ids.contains(id),
            Self::Material {
                selected: MaterialSelection::Package { excluded },
                ..
            } => !excluded.contains(id),
        }
    }
}

fn index_entry(selection: Option<&AssetSelection<'_>>) -> bool {
    match selection {
        Some(AssetSelection::Material { budget, .. }) => budget.index_entry(),
        _ => true, // public inventory and import behavior are unchanged
    }
}

type InstallationMap<'a> = BTreeMap<&'a str, AssetSelection<'a>>;
type InstallationFilter<'a> = Option<&'a InstallationMap<'a>>;

#[derive(Clone, Copy)]
enum RootRead<'a> {
    Inventory,
    Detail,
    Selected(&'a InstallationMap<'a>),
}

/// All providers in one material request share the same budget, including the work
/// required to locate installations before the exact ID is known.
fn request_budget<'a>(filter: InstallationFilter<'a>) -> Option<&'a PackageBudget> {
    filter?.values().next()?.budget()
}

fn includes_installation(
    filter: InstallationFilter<'_>,
    provider: &str,
    source: SkillSource,
    root: &Utf8Path,
) -> bool {
    filter.is_none_or(|ids| ids.contains_key(installation_id(provider, source, root).as_str()))
}

/// Establish material identity before loading Markdown; aliases are manifest keys, not display names.
struct AssetReader<'a> {
    root: &'a Utf8Path,
    plugin_id: String,
    filter: InstallationFilter<'a>,
    registered: HashSet<blake3::Hash>,
}
impl<'a> AssetReader<'a> {
    fn selection(&self) -> Option<&'a AssetSelection<'a>> {
        self.filter?.get(self.plugin_id.as_str())
    }

    fn register(
        &mut self,
        kind: ClaudePluginAssetKind,
        path: Option<&Utf8Path>,
        alias: Option<&str>,
    ) -> Option<String> {
        if matches!(self.selection(), Some(AssetSelection::Material { budget, .. }) if budget.exceeded())
        {
            return None;
        }
        let relative = match path {
            Some(p) => Some(
                p.strip_prefix(self.root)
                    .ok()?
                    .as_str()
                    .replace(std::path::MAIN_SEPARATOR, "/"),
            ),
            None => None,
        };
        let local = blake3::hash(
            &serde_json::to_vec(&(kind, relative, alias)).expect("asset locator serializes"),
        );
        let id = format!("{}:{}", self.plugin_id, local.to_hex());
        let included = self.filter.is_none_or(|filter| {
            filter
                .get(self.plugin_id.as_str())
                .is_some_and(|selection| {
                    selection.locators_only()
                        || selection.ids().is_some_and(|ids| ids.contains(id.as_str()))
                })
        });
        // Overlapping directories can yield the same locator. Register before reading
        // Markdown, retaining separate aliases even when they share a source path.
        (included && self.registered.insert(local)).then_some(id)
    }
    fn file(
        &mut self,
        kind: ClaudePluginAssetKind,
        path: &Utf8Path,
        default_name: &str,
        alias: Option<&str>,
    ) -> Option<ClaudePluginAsset> {
        let asset_id = self.register(kind, Some(path), alias)?;
        let material = self.selection().is_some_and(AssetSelection::locators_only);
        let (name, description) = if material {
            if kind == ClaudePluginAssetKind::Skill && !path.join(SKILL_FILE).is_file() {
                return None;
            }
            (default_name.to_owned(), String::new())
        } else {
            let doc = if kind == ClaudePluginAssetKind::Skill {
                let file = path.join(SKILL_FILE);
                if !is_local(path, &file) {
                    return None;
                }
                file
            } else {
                path.to_owned()
            };
            let (name, description, _) = read_markdown(self.root, &doc, default_name)?;
            (name, description)
        };
        Some(ClaudePluginAsset {
            asset_id,
            reference_name: if material {
                alias.unwrap_or(default_name).to_owned()
            } else {
                String::new()
            },
            kind,
            importable: kind != ClaudePluginAssetKind::Command,
            import_blocker: None,
            support_revision: None,
            name: alias.map(str::to_owned).unwrap_or(name),
            description,
            path: Some(path.to_string()),
            content: None,
        })
    }
}

impl InstalledPlugin {
    /// Read a selected document only after reconfirming its canonical location under the installation.
    pub fn asset_path(&self, asset: &ClaudePluginAsset) -> Option<Utf8PathBuf> {
        let root = Utf8Path::new(&self.install_path).canonicalize_utf8().ok()?;
        let path = Utf8Path::new(asset.path.as_deref()?)
            .canonicalize_utf8()
            .ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        if asset.kind == ClaudePluginAssetKind::Skill {
            let doc = path.join(SKILL_FILE).canonicalize_utf8().ok()?;
            if doc.parent() != Some(path.as_path()) || !doc.is_file() {
                return None;
            }
        } else if !path.is_file() {
            return None;
        }
        Some(path)
    }

    /// Buddy selections carry just the verified definition bytes, never its surrounding bundle.
    pub fn definition_only(&self) -> bool {
        buddy::definition_only(self)
    }

    /// Revalidate the same dedicated Skill directory before copying its inert support files.
    pub fn declarative_skill_files(
        &self,
        asset: &ClaudePluginAsset,
    ) -> Option<Vec<(String, String)>> {
        if !self.definition_only()
            || !asset.importable
            || asset.kind != ClaudePluginAssetKind::Skill
        {
            return None;
        }
        let root = Utf8Path::new(&self.install_path);
        let rel = Utf8Path::new(asset.path.as_deref()?)
            .strip_prefix(root)
            .ok()?;
        let dir = buddy::open_canonical_dir(root)?;
        let content = asset.content.as_ref()?;
        if buddy::bounded_file(
            &dir,
            &rel.join(SKILL_FILE),
            super::SKILL_BUNDLE_MAX_FILE_BYTES,
        )?
        .as_str()
            != content
        {
            return None;
        }
        let bundle = buddy_support::inspect(
            &dir,
            rel,
            content.len(),
            &mut (super::SKILL_BUNDLE_MAX_FILES * 4),
            None,
            true,
        )
        .ok()?;
        (Some(bundle.revision) == asset.support_revision).then_some(bundle.files)
    }

    pub fn asset_body(&self, asset: &ClaudePluginAsset) -> Option<String> {
        if self.definition_only() {
            return crate::frontmatter::parse_optional_frontmatter_document(
                asset.content.as_deref()?,
            )
            .ok()
            .map(|doc| doc.body);
        }
        if let Some(body) = &asset.content {
            return Some(body.clone());
        }
        let path = self.asset_path(asset)?;
        let path = if asset.kind == ClaudePluginAssetKind::Skill {
            path.join(SKILL_FILE)
        } else {
            path
        };
        read_markdown(Utf8Path::new(&self.install_path), &path, &asset.name)
            .map(|(_, _, body)| body)
    }
}

/// Claude Code 的 plugins 根目录：`CLAUDE_CODE_PLUGIN_CACHE_DIR` 优先，
/// 否则 `<home>/.claude/plugins`。
pub fn claude_plugins_root(home: &Utf8Path) -> Utf8PathBuf {
    claude_plugins_root_with_override(
        home,
        std::env::var(CLAUDE_PLUGIN_CACHE_DIR_ENV).ok().as_deref(),
    )
}

pub fn claude_plugins_root_with_override(
    home: &Utf8Path,
    override_dir: Option<&str>,
) -> Utf8PathBuf {
    override_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(Utf8PathBuf::from)
        .unwrap_or_else(|| home.join(".claude").join("plugins"))
}

/// 扫描全部可发现的 plugin，按 plugin 名排序。
pub fn scan_claude_plugins(
    plugins_root: &Utf8Path,
    home: &Utf8Path,
    project_root: Option<&Utf8Path>,
) -> Vec<InstalledPlugin> {
    scan_claude_plugins_filtered(plugins_root, home, project_root, None)
}

fn scan_claude_plugins_filtered(
    plugins_root: &Utf8Path,
    home: &Utf8Path,
    project_root: Option<&Utf8Path>,
    filter: InstallationFilter<'_>,
) -> Vec<InstalledPlugin> {
    let budget = request_budget(filter);
    let mut roots = installed_plugin_roots(plugins_root, project_root, true, filter);

    let synced = plugins_root.join(SYNCED_DIR);
    if synced.is_dir() {
        for child in indexed_subdirs(&synced, budget) {
            collect_synced_roots(&child, 0, &mut roots, filter);
        }
    }

    roots.extend(skill_plugin_roots(home, SkillSource::Global, filter));
    if let Some(project) = project_root {
        roots.extend(skill_plugin_roots(project, SkillSource::Project, filter));
    }

    scan_roots(roots, filter)
}

fn scan_roots(roots: Vec<PluginRoot>, filter: InstallationFilter<'_>) -> Vec<InstalledPlugin> {
    let mut seen = BTreeSet::new();
    let read = filter.map_or(RootRead::Inventory, RootRead::Selected);
    let mut plugins: Vec<_> = roots
        .into_iter()
        .filter(|p| p.requested(filter))
        .filter(|p| seen.insert(p.plugin_id.clone()) && p.root.is_dir())
        .filter_map(|p| scan_root(p, read))
        .collect();
    plugins.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.install_path.cmp(&right.install_path))
    });
    plugins
}

#[cfg(test)]
thread_local! {
    pub(crate) static PROJECT_PLUGIN_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn skill_plugin_roots(
    base: &Utf8Path,
    source: SkillSource,
    filter: InstallationFilter<'_>,
) -> Vec<PluginRoot> {
    #[cfg(test)]
    if source == SkillSource::Project {
        PROJECT_PLUGIN_SCANS.with(|scans| scans.set(scans.get() + 1));
    }
    let store = base.join(".claude/skills");
    if !is_local(base, &store) {
        return Vec::new();
    }
    let budget = request_budget(filter);
    // The directory entries are immediate, non-link children. Reject non-matching
    // locators without a per-entry manifest probe. Hits still revalidate containment
    // and recompute the canonical ID; this lexical comparison is not authority.
    let normalized = budget.map(|_| crate::storage::normalize_workspace_path(&store));
    indexed_subdirs(&store, budget)
        .into_iter()
        .filter(|dir| {
            if let (Some(parent), Some(wanted)) = (&normalized, filter) {
                let mut child = format!("{parent}/{}", dir.file_name().unwrap_or_default());
                if cfg!(windows) {
                    child.make_ascii_lowercase();
                }
                if !wanted.contains_key(installation_key("claude-acp", source, &child).as_str()) {
                    return false;
                }
            }
            // Discovery identifies an entry, not its validity. Let read_manifest
            // reject a broken link or directory without losing the unavailable row.
            let parent = dir.join(MANIFEST_DIR);
            is_local(&store, dir)
                && is_local(dir, &parent)
                && parent.join(MANIFEST_FILE).symlink_metadata().is_ok()
        })
        .map(|root| PluginRoot::new(root, source))
        .collect()
}

#[cfg(test)]
pub(crate) fn scan_project_plugins(project: &Utf8Path) -> Vec<InstalledPlugin> {
    scan_roots(
        skill_plugin_roots(project, SkillSource::Project, None),
        None,
    )
}

/// Re-discover installation roots in the selected scope. Only matching installations
/// have their manifests/assets loaded; supplied IDs are compared, never converted to paths.
pub fn scan_selected_plugins<'a>(
    project: Option<&Utf8Path>,
    ids: impl IntoIterator<Item = &'a str>,
) -> Vec<InstalledPlugin> {
    scan_selected_installations(project, &selected_assets(ids))
}

fn selected_assets<'a>(
    ids: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<&'a str, AssetSelection<'a>> {
    let mut installations = BTreeMap::new();
    for id in ids {
        if let Some((install, _)) = id.split_once(':')
            && let AssetSelection::Ids(ids) = installations
                .entry(install)
                .or_insert_with(|| AssetSelection::Ids(BTreeSet::new()))
        {
            ids.insert(id);
        }
    }
    installations
}

fn scan_selected_installations(
    project: Option<&Utf8Path>,
    installations: &BTreeMap<&str, AssetSelection<'_>>,
) -> Vec<InstalledPlugin> {
    if installations.is_empty() {
        return Vec::new();
    }
    match project {
        Some(project) => {
            let mut roots = Vec::new();
            if installations
                .keys()
                .any(|id| id.starts_with(PROJECT_REGISTRY_PREFIX))
            {
                // A project-scoped registry selection requires only the Claude registry, not
                // the other user inventories. Resolve the explicit override before looking up home.
                let registry = std::env::var(CLAUDE_PLUGIN_CACHE_DIR_ENV).ok();
                let registry = registry
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(Utf8PathBuf::from)
                    .or_else(|| {
                        dirs::home_dir()
                            .and_then(|p| Utf8PathBuf::from_path_buf(p).ok())
                            .map(|h| claude_plugins_root_with_override(&h, None))
                    });
                if let Some(registry) = registry {
                    roots.extend(installed_plugin_roots(
                        &registry,
                        Some(project),
                        false,
                        Some(installations),
                    ));
                }
            }
            if installations
                .keys()
                .any(|id| !id.starts_with(PROJECT_REGISTRY_PREFIX))
            {
                roots.extend(skill_plugin_roots(
                    project,
                    SkillSource::Project,
                    Some(installations),
                ));
            }
            scan_roots(roots, Some(installations))
        }
        None => scan_installed_plugins_filtered(None, Some(installations)),
    }
}

fn is_local(root: &Utf8Path, path: &Utf8Path) -> bool {
    let (Ok(root), Ok(path)) = (root.canonicalize_utf8(), path.canonicalize_utf8()) else {
        return false;
    };
    path.starts_with(root)
}

/// 一个待解析的 plugin 根目录。
struct PluginRoot {
    root: Utf8PathBuf,
    source: SkillSource,
    plugin_id: String,
    /// 目录名不能代表 plugin 名时的名称提示（如 synced 下的版本号目录）。
    name_hint: Option<String>,
}

// A registry or synced installation may legitimately have no manifest. Bind that
// layout to its own opaque locator so losing a declaration cannot expand a selection.
const LAYOUT_ONLY_SUFFIX: &str = "-layout";

impl PluginRoot {
    fn requested(&self, filter: InstallationFilter<'_>) -> bool {
        filter.is_none_or(|ids| {
            ids.contains_key(self.plugin_id.as_str())
                || ids.contains_key(format!("{}{LAYOUT_ONLY_SUFFIX}", self.plugin_id).as_str())
        })
    }

    fn new(root: Utf8PathBuf, source: SkillSource) -> Self {
        let plugin_id = installation_id("claude-acp", source, &root);
        Self {
            root,
            source,
            plugin_id,
            name_hint: None,
        }
    }
}

/// 解析一个 plugin 根目录。
pub fn scan_plugin_root(root: &Utf8Path, source: SkillSource) -> InstalledPlugin {
    scan_root(PluginRoot::new(root.to_owned(), source), RootRead::Detail)
        .expect("a direct scan returns either a plugin or its unavailable marker")
}

fn scan_root(mut entry: PluginRoot, read: RootRead<'_>) -> Option<InstalledPlugin> {
    let filter = match read {
        RootRead::Selected(filter) => Some(filter),
        RootRead::Inventory | RootRead::Detail => None,
    };
    let root = entry.root.as_path();
    let Some(manifest) = read_manifest(root) else {
        // Only previously identified roots get a row; no default asset scan and no
        // usable installation when resolving a selection for import or send.
        return filter.is_none().then(|| {
            let name = entry
                .name_hint
                .unwrap_or_else(|| root.file_name().unwrap_or("plugin").to_owned());
            InstalledPlugin {
                provenance: PluginProvenance::HostInventory,
                can_forget: false,
                unavailable: true,
                provider_id: "claude-acp",
                display_name: name.clone(),
                name,
                description: String::new(),
                version: String::new(),
                plugin_id: entry.plugin_id,
                install_path: String::new(),
                source: entry.source,
                assets: vec![],
                material_manifest: None,
                has_hooks: false,
                has_mcp_servers: false,
            }
        });
    };
    let (manifest, revision) = match manifest {
        ClaudeManifest::LayoutOnly => {
            entry.plugin_id.push_str(LAYOUT_ONLY_SUFFIX);
            (None, None)
        }
        ClaudeManifest::Declared(value, hash) => (Some(value), Some(hash)),
    };
    if filter.is_some_and(|ids| !ids.contains_key(entry.plugin_id.as_str())) {
        return None;
    }
    let source = entry.source;
    let name_hint = entry.name_hint.as_deref();
    let mut reader = AssetReader {
        registered: HashSet::new(),
        root,
        plugin_id: entry.plugin_id,
        filter,
    };
    let manifest_text = |key: &str| {
        manifest
            .as_ref()
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let dir_name = root.file_name().unwrap_or("plugin").to_string();
    let fallback_name = name_hint
        .filter(|hint| !hint.is_empty())
        .unwrap_or(&dir_name);
    let name = manifest_text("name").unwrap_or_else(|| fallback_name.to_string());
    let mut assets: Vec<ClaudePluginAsset> = Vec::new();

    // skills：默认目录之外追加清单声明的目录。
    let default_skills_dir = root.join("skills");
    if default_skills_dir.is_dir() {
        collect_skills(&mut reader, &default_skills_dir, &mut assets);
    }
    let declared_skills = manifest.as_ref().and_then(|value| value.get("skills"));
    let selection = reader.selection();
    for relative in declared_paths(declared_skills, selection) {
        let Some(dir) = contained_path(root, relative) else {
            continue;
        };
        if dir.is_dir() {
            collect_skills(&mut reader, &dir, &mut assets);
        }
    }
    // 根目录自带 SKILL.md、没有 skills/ 也没有清单声明时，整个 plugin 是单个 skill。
    if !default_skills_dir.exists() && declared_skills.is_none() && root.join(SKILL_FILE).is_file()
    {
        assets.extend(reader.file(ClaudePluginAssetKind::Skill, root, &name, None));
    }

    // commands：清单声明替换默认目录；对象形式支持 source 文件与 content 内联。
    let mut command_files: Vec<(Utf8PathBuf, String)> = Vec::new();
    match manifest.as_ref().and_then(|value| value.get("commands")) {
        None => command_files.extend(markdown_targets(&reader, "commands")),
        Some(Value::Object(map)) => {
            for (command_name, spec) in map.iter().take_while(|_| index_entry(selection)) {
                let fields = spec.as_object();
                let inline = fields
                    .and_then(|value| value.get("content"))
                    .and_then(Value::as_str);
                let source_path = fields
                    .and_then(|value| value.get("source"))
                    .and_then(Value::as_str);
                let declared_description = fields
                    .and_then(|value| value.get("description"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match (inline, source_path) {
                    (Some(content), _) => {
                        if let Some(asset_id) = reader.register(
                            ClaudePluginAssetKind::Command,
                            None,
                            Some(command_name),
                        ) {
                            let included = selection.is_none_or(|s| s.includes(&asset_id));
                            let body = match selection.and_then(AssetSelection::budget) {
                                None if matches!(read, RootRead::Inventory) => None,
                                None => Some(content.to_owned()), // explicit detail / import
                                Some(_) if !included => None,
                                Some(budget) => {
                                    // Reserve the selected command before retaining its bytes.
                                    // Package digests enforce the same file/byte limits but
                                    // never keep the text. Single-asset digests need only metadata.
                                    if selection.is_some_and(AssetSelection::locators_only)
                                        && !budget.charge_file(content.len() as u64)
                                    {
                                        return None;
                                    }
                                    budget.with_body.then(|| content.to_owned())
                                }
                            };
                            assets.push(ClaudePluginAsset {
                                kind: ClaudePluginAssetKind::Command,
                                importable: false,
                                import_blocker: None,
                                support_revision: None,
                                name: command_name.clone(),
                                description: if included {
                                    declared_description.trim().to_string()
                                } else {
                                    String::new()
                                },
                                path: None,
                                reference_name: if selection.is_some_and(AssetSelection::send) {
                                    command_name.clone()
                                } else {
                                    String::new()
                                },
                                content: body,
                                asset_id,
                            });
                        }
                    }
                    (None, Some(path)) => {
                        if let Some((file, _)) = markdown_targets(&reader, path).into_iter().next()
                        {
                            assets.extend(reader.file(
                                ClaudePluginAssetKind::Command,
                                &file,
                                command_name,
                                Some(command_name),
                            ));
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        paths => {
            for path in declared_paths(paths, selection) {
                command_files.extend(markdown_targets(&reader, path));
            }
        }
    }
    for (file, default_name) in command_files {
        assets.extend(reader.file(ClaudePluginAssetKind::Command, &file, &default_name, None));
    }

    // agents：清单声明替换默认目录；声明项必须是文件。
    let mut agent_files: Vec<(Utf8PathBuf, String)> = Vec::new();
    match manifest.as_ref().and_then(|value| value.get("agents")) {
        None if is_local(root, &root.join("agents")) => {
            agent_files.extend(recursive_markdown_files(&root.join("agents"), selection))
        }
        paths => {
            for path in declared_paths(paths, selection) {
                agent_files.extend(markdown_targets(&reader, path));
            }
        }
    }
    for (file, default_name) in agent_files {
        assets.extend(reader.file(ClaudePluginAssetKind::Agent, &file, &default_name, None));
    }

    assets.sort_by(|left, right| (left.kind, &left.name).cmp(&(right.kind, &right.name)));
    let mut material_manifest = material_manifest(selection, manifest.as_ref());
    if let (Some(material), Some(revision)) = (&mut material_manifest, revision)
        && assets
            .iter()
            .any(|a| a.path.is_none() && a.content.is_none())
    {
        material.inline = Some(InlineLookup {
            root: root.to_owned(),
            revision,
            commands: None,
        });
    }
    Some(InstalledPlugin {
        provenance: PluginProvenance::HostInventory,
        can_forget: false,
        unavailable: false,
        provider_id: "claude-acp",
        display_name: manifest_text("displayName").unwrap_or_else(|| name.clone()),
        description: manifest_text("description").unwrap_or_default(),
        version: manifest_text("version").unwrap_or_default(),
        has_hooks: root.join("hooks").join("hooks.json").is_file()
            || manifest_has_key(&manifest, "hooks"),
        has_mcp_servers: root.join(".mcp.json").is_file()
            || manifest_has_key(&manifest, "mcpServers"),
        material_manifest,
        name,
        install_path: root.to_string(),
        plugin_id: reader.plugin_id,
        source,
        assets,
    })
}

/// 扫描当前用户的 Claude Code plugin（plugins 根与 home 均按官方规则解析）。
pub fn scan_installed_plugins(project_root: Option<&Utf8Path>) -> Vec<InstalledPlugin> {
    scan_installed_plugins_filtered(project_root, None)
}
fn scan_installed_plugins_filtered(
    project_root: Option<&Utf8Path>,
    filter: InstallationFilter<'_>,
) -> Vec<InstalledPlugin> {
    let Some(home) = dirs::home_dir().and_then(|home| Utf8PathBuf::from_path_buf(home).ok()) else {
        return Vec::new();
    };
    let mut plugins =
        scan_claude_plugins_filtered(&claude_plugins_root(&home), &home, project_root, filter);
    let qwen = std::env::var("QWEN_HOME")
        .ok()
        .filter(|dir| !dir.is_empty())
        .map(Utf8PathBuf::from)
        .unwrap_or_else(|| home.join(".qwen"));
    plugins.extend(scan_extensions(
        filter,
        "qwen-code",
        &qwen.join("extensions"),
        &[
            "qwen-extension.json",
            ".claude-plugin/plugin.json",
            "plugin.json",
        ],
    ));
    plugins.extend(scan_extensions(
        filter,
        "gemini",
        &home.join(".gemini/extensions"),
        &["gemini-extension.json"],
    ));
    let config_root = |variable: &str, default: &str| {
        std::env::var(variable)
            .ok()
            .filter(|d| !d.trim().is_empty())
            .map(Utf8PathBuf::from)
            .unwrap_or_else(|| home.join(default))
    };
    // Mixed Forge selections already route CLI entries directly to their authority.
    if filter.is_none_or(|ids| ids.keys().any(|id| id.starts_with(buddy::CLI_PREFIX))) {
        let buddy_root = config_root("CODEBUDDY_CONFIG_DIR", ".codebuddy").join("plugins");
        plugins.extend(buddy::scan_cli_cache(
            filter,
            &buddy_root,
            project_root,
            true,
        ));
    }
    plugins.extend(scan_codex_cache(
        filter,
        &config_root("CODEX_HOME", ".codex").join("plugins/cache"),
    ));
    plugins
}

/// Read only the supplied CLI registry/cache; useful without ambient host discovery.
pub fn scan_codebuddy_plugins(
    store: &Utf8Path,
    project: Option<&Utf8Path>,
) -> Vec<InstalledPlugin> {
    buddy::scan_cli_cache(None, store, project, true)
}

#[cfg(test)]
fn scan_codebuddy_cache(filter: InstallationFilter<'_>, store: &Utf8Path) -> Vec<InstalledPlugin> {
    buddy::scan_cli_cache(filter, store, None, true)
}

fn scan_codex_cache(filter: InstallationFilter<'_>, cache: &Utf8Path) -> Vec<InstalledPlugin> {
    // Upstream core-plugin-common/installed.rs: local wins, else compare by semver when both parse.
    let budget = request_budget(filter);
    indexed_subdirs(cache, budget)
        .into_iter()
        .flat_map(|market| indexed_subdirs(&market, budget))
        .filter_map(|base| {
            let mut versions = indexed_subdirs(&base, budget);
            versions.retain(|p| {
                p.file_name().is_some_and(|s| {
                    s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
                })
            });
            let version = versions
                .iter()
                .find(|p| p.file_name() == Some("local"))
                .or_else(|| {
                    versions.iter().max_by(|a, b| {
                        let (a, b) = (
                            a.file_name().unwrap_or_default(),
                            b.file_name().unwrap_or_default(),
                        );
                        match (semver::Version::parse(a), semver::Version::parse(b)) {
                            (Ok(a), Ok(b)) => a.cmp(&b),
                            _ => a.cmp(b),
                        }
                    })
                })?;
            read_extension(
                filter,
                "codex-acp",
                version,
                &[
                    "plugin.json",
                    ".codex-plugin/plugin.json",
                    ".claude-plugin/plugin.json",
                    ".cursor-plugin/plugin.json",
                ],
            )
        })
        .collect()
}

/// Only directory-backed installations and their independent Skill documents. Do not
/// execute extension modules, traverse marketplaces, or treat installed as enabled.
fn scan_extensions(
    filter: InstallationFilter<'_>,
    provider: &'static str,
    store: &Utf8Path,
    manifests: &[&str],
) -> Vec<InstalledPlugin> {
    indexed_subdirs(store, request_budget(filter))
        .into_iter()
        .filter_map(|root| read_extension(filter, provider, &root, manifests))
        .collect()
}

fn read_extension(
    filter: InstallationFilter<'_>,
    provider: &'static str,
    root: &Utf8Path,
    manifests: &[&str],
) -> Option<InstalledPlugin> {
    if !includes_installation(filter, provider, SkillSource::Global, root) {
        return None;
    }
    let mut reader = AssetReader {
        registered: HashSet::new(),
        root,
        plugin_id: installation_id(provider, SkillSource::Global, root),
        filter,
    };
    let canonical = root.canonicalize_utf8().ok()?;
    let local = |path: &Utf8Path| {
        path.canonicalize_utf8()
            .ok()
            .is_some_and(|p| p.starts_with(&canonical))
    };
    let manifest = manifests.iter().find_map(|relative| {
        let file = root.join(relative);
        if !file.is_file() || !local(&file) || file.metadata().ok()?.len() > 1024 * 1024 {
            return None;
        }
        let value: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        if *relative == "plugin.json"
            && value["$schema"].as_str()
                != Some("https://agent-plugins.org/schemas/1.0.0/plugin.schema.json")
        {
            return None;
        }
        value["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty())?;
        Some(value)
    })?;
    let skills = root.join("skills");
    let mut assets = Vec::new();
    if skills.is_dir() && local(&skills) {
        for dir in indexed_subdirs(&skills, request_budget(filter)) {
            assets.extend(reader.file(
                ClaudePluginAssetKind::Skill,
                &dir,
                dir.file_name().unwrap_or("skill"),
                None,
            ));
        }
    }
    let name = manifest["name"].as_str()?.to_owned();
    Some(InstalledPlugin {
        provenance: PluginProvenance::HostInventory,
        can_forget: false,
        unavailable: false,
        provider_id: provider,
        display_name: manifest["displayName"].as_str().unwrap_or(&name).to_owned(),
        name,
        description: manifest["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        version: manifest["version"].as_str().unwrap_or_default().to_owned(),
        install_path: root.to_string(),
        material_manifest: material_manifest(reader.selection(), Some(&manifest)),
        plugin_id: reader.plugin_id,
        source: SkillSource::Global,
        assets,
        has_hooks: manifest.get("hooks").is_some(),
        has_mcp_servers: manifest.get("mcpServers").is_some() || root.join("mcp.json").is_file(),
    })
}

fn manifest_has_key(manifest: &Option<Value>, key: &str) -> bool {
    manifest
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|map| map.contains_key(key))
}

enum ClaudeManifest {
    LayoutOnly,
    Declared(Value, blake3::Hash),
}

/// Only verified absence permits the standard layout. A broken link, inaccessible
/// entry, non-object JSON or oversized file makes this installation unavailable.
fn read_manifest(root: &Utf8Path) -> Option<ClaudeManifest> {
    use std::io::{ErrorKind, Read};
    let dir = open_canonical_dir(root)?;
    match dir.symlink_metadata(MANIFEST_DIR) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(ClaudeManifest::LayoutOnly),
        Ok(meta) if meta.is_dir() => (),
        _ => return None,
    }
    let relative = Utf8Path::new(MANIFEST_DIR).join(MANIFEST_FILE);
    match dir.symlink_metadata(&relative) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(ClaudeManifest::LayoutOnly),
        Ok(meta) if meta.is_file() && meta.len() <= super::SKILL_BUNDLE_MAX_FILE_BYTES => (),
        _ => return None,
    }
    let file = super::runtime::open_relative(&dir, &relative).ok()?;
    let mut raw = Vec::new();
    file.take(super::SKILL_BUNDLE_MAX_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > super::SKILL_BUNDLE_MAX_FILE_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(&raw).ok()?;
    value.as_object()?;
    Some(ClaudeManifest::Declared(value, blake3::hash(&raw)))
}

const PROJECT_REGISTRY_PREFIX: &str = "project-registry-";

fn read_registry(store: &Utf8Path, budget: Option<&PackageBudget>) -> Option<Value> {
    let path = store.join(INSTALLED_PLUGINS_FILE);
    let Some(budget) = budget else {
        return serde_json::from_slice(&std::fs::read(path).ok()?).ok();
    };
    use std::io::Read;
    let file = super::runtime::open_relative(
        &open_canonical_dir(store)?,
        Utf8Path::new(INSTALLED_PLUGINS_FILE),
    )
    .ok()?;
    let mut raw = Vec::new();
    file.take(super::SKILL_BUNDLE_MAX_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > super::SKILL_BUNDLE_MAX_FILE_BYTES {
        budget.remaining.set(None);
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

fn registry_records(registry: &Value) -> impl Iterator<Item = &Value> {
    registry["plugins"]
        .as_object()
        .into_iter()
        .flat_map(|groups| groups.values())
        .filter_map(Value::as_array)
        .flatten()
}

/// An installed_plugins.json v2 record, not the location of its cached files, grants scope.
fn installed_plugin_roots(
    store: &Utf8Path,
    project: Option<&Utf8Path>,
    include_global: bool,
    filter: InstallationFilter<'_>,
) -> Vec<PluginRoot> {
    let budget = request_budget(filter);
    let Some(registry) = read_registry(store, budget).filter(|r| r["version"].as_u64() == Some(2))
    else {
        return Vec::new();
    };
    let current = project
        .filter(|p| p.is_dir())
        .and_then(|p| p.canonicalize_utf8().ok());
    registry_records(&registry)
        .take_while(|_| budget.is_none_or(PackageBudget::index_entry))
        .filter_map(|record| {
            let root = Utf8Path::new(record["installPath"].as_str()?);
            if !root.is_absolute() {
                return None;
            }
            match record["scope"].as_str()? {
                "user" | "managed" if include_global && record["projectPath"].is_null() => {
                    Some(PluginRoot::new(root.to_owned(), SkillSource::Global))
                }
                "project" | "local" => {
                    let current = current.as_ref()?;
                    let owner = Utf8Path::new(record["projectPath"].as_str()?);
                    if !owner.is_absolute()
                        || owner.canonicalize_utf8().ok()?.as_path() != current.as_path()
                    {
                        return None;
                    }
                    // Multiple projects can use the same cache directory. Bind the opaque id to
                    // the verified owner so a selection cannot follow a reassigned installation.
                    let canonical = root.canonicalize_utf8().ok()?;
                    let digest = blake3::hash(
                        &serde_json::to_vec(&(current, canonical))
                            .expect("installation locator serializes"),
                    );
                    Some(PluginRoot {
                        root: root.to_owned(),
                        source: SkillSource::Project,
                        plugin_id: format!("{PROJECT_REGISTRY_PREFIX}{}", digest.to_hex()),
                        name_hint: None,
                    })
                }
                _ => None,
            }
        })
        .collect()
}

fn collect_synced_roots(
    dir: &Utf8Path,
    depth: usize,
    roots: &mut Vec<PluginRoot>,
    filter: InstallationFilter<'_>,
) {
    let budget = request_budget(filter);
    let mut children = Vec::new();
    let is_plugin = if let Some(budget) = budget {
        // Visiting a synced container should not issue seven metadata probes for every
        // unrelated child. Detect layout markers while enumerating its children once.
        if budget.exceeded() {
            return;
        }
        let Ok(entries) = dir.read_dir_utf8() else {
            return;
        };
        let mut matched = false;
        for entry in entries {
            if !budget.index_entry() {
                return;
            }
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            if [
                MANIFEST_DIR,
                SKILL_FILE,
                ".mcp.json",
                "hooks",
                "skills",
                "commands",
                "agents",
            ]
            .iter()
            .any(|marker| name.eq_ignore_ascii_case(marker))
                && looks_like_plugin_root(dir)
            {
                matched = true;
                break;
            }
            if depth < SYNCED_SEARCH_MAX_DEPTH && entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                children.push(entry.path().to_owned());
            }
        }
        matched
    } else {
        looks_like_plugin_root(dir)
    };
    if is_plugin {
        let mut entry = PluginRoot::new(dir.to_owned(), SkillSource::Global);
        if !entry.requested(filter) {
            return;
        }
        // `synced/<plugin>/<version>/` 形态下目录名是版本号，plugin 名在上一层。
        entry.name_hint = is_version_like(dir).then(|| parent_name(dir)).flatten();
        roots.push(entry);
        return;
    }
    if depth >= SYNCED_SEARCH_MAX_DEPTH {
        return;
    }
    if budget.is_none() {
        children = indexed_subdirs(dir, None);
    }
    for child in children {
        collect_synced_roots(&child, depth + 1, roots, filter);
    }
}

fn is_version_like(dir: &Utf8Path) -> bool {
    dir.file_name()
        .and_then(|name| name.chars().next())
        .is_some_and(|first| first.is_ascii_digit())
}

fn parent_name(dir: &Utf8Path) -> Option<String> {
    dir.parent()?.file_name().map(str::to_string)
}

fn looks_like_plugin_root(dir: &Utf8Path) -> bool {
    dir.join(MANIFEST_DIR).join(MANIFEST_FILE).is_file()
        || dir.join(SKILL_FILE).is_file()
        || dir.join(".mcp.json").is_file()
        || dir.join("hooks").join("hooks.json").is_file()
        || ["skills", "commands", "agents"]
            .iter()
            .any(|name| dir.join(name).is_dir())
}

fn declared_paths<'a>(
    value: Option<&'a Value>,
    selection: Option<&'a AssetSelection<'a>>,
) -> impl Iterator<Item = &'a str> {
    let values = match value {
        Some(Value::Array(values)) => values.as_slice(),
        Some(value) => std::slice::from_ref(value),
        None => &[],
    };
    values
        .iter()
        .take_while(move |_| index_entry(selection))
        .filter_map(Value::as_str)
}

fn indexed_subdirs(dir: &Utf8Path, budget: Option<&PackageBudget>) -> Vec<Utf8PathBuf> {
    if budget.is_some_and(PackageBudget::exceeded) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir.as_std_path()) else {
        return Vec::new();
    };
    let mut dirs: Vec<Utf8PathBuf> = entries
        .take_while(|_| budget.is_none_or(PackageBudget::index_entry))
        .flatten()
        .filter(|entry| {
            if budget.is_some() {
                entry.file_type().is_ok_and(|ty| ty.is_dir())
            } else {
                let path = entry.path();
                !is_symlink(&path) && path.is_dir()
            }
        })
        .filter_map(|entry| Utf8PathBuf::from_path_buf(entry.path()).ok())
        .collect();
    if budget.is_some_and(PackageBudget::exceeded) {
        return Vec::new();
    }
    dirs.sort();
    dirs
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// 解析相对 plugin 根的声明路径；绝对路径与含 `..` 的路径在根之外，忽略。
fn contained_path(root: &Utf8Path, relative: &str) -> Option<Utf8PathBuf> {
    if relative.len() > crate::workflow_dependency::discovery::MAX_REFERENCE_BYTES {
        return None;
    }
    let parts = Path::new(relative.trim())
        .components()
        .filter(|p| *p != Component::CurDir);
    for (i, part) in parts.clone().enumerate() {
        let Component::Normal(name) = part else {
            return None;
        };
        // A drive prefix embedded as a later component must not reset PathBuf::push.
        if i >= crate::workflow_dependency::discovery::MAX_PATH_COMPONENTS
            || !matches!(
                Path::new(name).components().next(),
                Some(Component::Normal(_))
            )
        {
            return None;
        }
    }
    let mut path = root.to_path_buf();
    path.reserve(relative.len());
    for part in parts {
        path.push(part.as_os_str().to_str()?);
    }
    Some(path)
}

fn collect_skills(
    reader: &mut AssetReader<'_>,
    dir: &Utf8Path,
    assets: &mut Vec<ClaudePluginAsset>,
) {
    if !is_local(reader.root, dir) {
        return;
    }
    let dirs = if dir.join(SKILL_FILE).is_file() {
        vec![dir.to_owned()]
    } else {
        indexed_subdirs(dir, request_budget(reader.filter))
    };
    for dir in dirs {
        assets.extend(reader.file(
            ClaudePluginAssetKind::Skill,
            &dir,
            dir.file_name().unwrap_or("skill"),
            None,
        ));
    }
}

/// 声明路径指向单个 Markdown 文件时就是它本身，指向目录时取目录内的平铺 Markdown。
fn markdown_targets(reader: &AssetReader<'_>, relative: &str) -> Vec<(Utf8PathBuf, String)> {
    let root = reader.root;
    let Some(path) = contained_path(root, relative) else {
        return Vec::new();
    };
    if path.is_file() {
        if has_markdown_extension(path.as_std_path()) {
            let name = path.file_stem().unwrap_or("command").to_string();
            return vec![(path, name)];
        }
        return Vec::new();
    }
    if !is_local(root, &path) {
        return Vec::new();
    }
    flat_markdown_files(&path, reader.selection())
}

fn flat_markdown_files(
    dir: &Utf8Path,
    selection: Option<&AssetSelection<'_>>,
) -> Vec<(Utf8PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(dir.as_std_path()) else {
        return Vec::new();
    };
    let mut files: Vec<(Utf8PathBuf, String)> = entries
        .take_while(|_| index_entry(selection))
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !has_markdown_extension(&path) {
                return None;
            }
            // Directory metadata is sufficient for ordinary file locators. Preserve the
            // inventory's link behavior; secure material opens still refuse links.
            let ty = entry.file_type().ok()?;
            if !ty.is_file() && !(ty.is_symlink() && path.is_file()) {
                return None;
            }
            let name = path.file_stem()?.to_str()?.to_string();
            Some((Utf8PathBuf::from_path_buf(path).ok()?, name))
        })
        .collect();
    files.sort();
    files
}

/// 递归收集 Markdown 文件；子目录路径是名称的一部分（官方 agents 约定）。
fn recursive_markdown_files(
    dir: &Utf8Path,
    selection: Option<&AssetSelection<'_>>,
) -> Vec<(Utf8PathBuf, String)> {
    let mut files: Vec<(Utf8PathBuf, String)> = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .max_depth(RECURSIVE_SCAN_MAX_DEPTH)
        .into_iter()
        .take_while(|_| index_entry(selection))
        .filter_map(walkdir::Result::ok)
        .filter(|entry| entry.file_type().is_file() && has_markdown_extension(entry.path()))
        .filter_map(|entry| {
            let relative = entry.path().strip_prefix(dir.as_std_path()).ok()?;
            let name = relative
                .with_extension("")
                .to_string_lossy()
                .chars()
                .map(|character| if character == '\\' { '/' } else { character })
                .collect();
            Some((
                Utf8PathBuf::from_path_buf(entry.path().to_path_buf()).ok()?,
                name,
            ))
        })
        .collect();
    files.sort();
    files
}

fn has_markdown_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// 读取带可选 frontmatter 的 Markdown：`(name, description, 正文)`；
/// name 缺省取 `default_name`，frontmatter 损坏时按无 frontmatter 处理。
fn read_markdown(
    root: &Utf8Path,
    path: &Utf8Path,
    default_name: &str,
) -> Option<(String, String, String)> {
    let path = path.canonicalize_utf8().ok()?;
    if !is_local(root, &path)
        || !path.is_file()
        || path.metadata().ok()?.len() > super::SKILL_BUNDLE_MAX_FILE_BYTES
    {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    Some(markdown_fields(&raw, default_name))
}

pub(crate) fn markdown_fields(raw: &str, default_name: &str) -> (String, String, String) {
    let document =
        crate::frontmatter::parse_optional_frontmatter_document(raw).unwrap_or_else(|_| {
            crate::frontmatter::FrontmatterDocument {
                fields: Default::default(),
                field_sources: Default::default(),
                body: raw.to_owned(),
            }
        });
    let field = |key: &str| {
        document
            .fields
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    (
        field("name").unwrap_or_else(|| default_name.to_string()),
        field("description").unwrap_or_default(),
        document.body,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Utf8Path, content: &str) {
        std::fs::create_dir_all(path.parent().expect("path has a parent")).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn temp_root(temp: &tempfile::TempDir) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap()
    }

    #[test]
    fn material_index_does_not_retain_unselected_inline_bodies() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp_root(&temp);
        let manifest = serde_json::json!({"commands": {
            "run": {"source": "./commands/run.md"},
            "unused": {"content": "x".repeat(900 * 1024)}
        }})
        .to_string();
        let mut ids = Vec::new();
        for i in 0..32 {
            let root = project.join(format!(".claude/skills/check-{i}"));
            write(&root.join(".claude-plugin/plugin.json"), &manifest);
            write(&root.join("commands/run.md"), "selected");
            let plugin = scan_plugin_root(&root, SkillSource::Project);
            ids.push(
                plugin
                    .assets
                    .into_iter()
                    .find(|a| a.name == "run")
                    .unwrap()
                    .asset_id,
            );
        }
        let budget = PackageBudget::new(true);
        let filter = ids
            .iter()
            .map(|id| {
                (
                    id.split_once(':').unwrap().0,
                    AssetSelection::Material {
                        selected: MaterialSelection::Assets(BTreeSet::from([id.as_str()])),
                        budget: &budget,
                    },
                )
            })
            .collect();
        let start = std::time::Instant::now();
        let plugins = scan_selected_installations(Some(&project), &filter);
        assert_eq!(plugins.len(), ids.len());
        assert!(!budget.exceeded());
        let inline: Vec<_> = plugins
            .iter()
            .flat_map(|p| &p.assets)
            .filter(|a| a.path.is_none())
            .collect();
        assert_eq!(inline.len(), ids.len(), "sibling locators remain available");
        let bytes = inline
            .iter()
            .filter_map(|a| a.content.as_ref())
            .map(String::len)
            .sum::<usize>();
        eprintln!(
            "32 x 900 KiB unselected inline: retained={bytes} elapsed={:?}",
            start.elapsed()
        );
        assert_eq!(bytes, 0);
    }

    #[test]
    fn selected_synced_and_codex_walks_spend_the_installation_index_budget() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp_root(&temp);
        write(
            &store.join("synced/market/demo/commands/check.md"),
            "selected",
        );
        write(
            &store.join("cache/market/demo/1.0.0/.codex-plugin/plugin.json"),
            r#"{"name":"demo"}"#,
        );
        for codex in [false, true] {
            let budget = PackageBudget::new(true);
            budget.indexed.set(PackageBudget::MAX_INDEX_ENTRIES - 2);
            let excluded = BTreeSet::new();
            let filter = BTreeMap::from([(
                "unmatched",
                AssetSelection::Material {
                    selected: MaterialSelection::Package {
                        excluded: &excluded,
                    },
                    budget: &budget,
                },
            )]);
            if codex {
                scan_codex_cache(Some(&filter), &store.join("cache"));
            } else {
                scan_claude_plugins_filtered(&store, &store, None, Some(&filter));
            }
            assert!(budget.exceeded());
            assert_eq!(budget.files.get(), 0);
        }
        assert_eq!(scan_claude_plugins(&store, &store, None).len(), 1);
        assert_eq!(scan_codex_cache(None, &store.join("cache")).len(), 1);
    }

    #[test]
    fn extension_inventory_requires_host_manifest_and_preserves_provider() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp_root(&temp);
        write(
            &store.join("one/plugin.json"),
            r#"{"name":"one","$schema":"https://agent-plugins.org/schemas/1.0.0/plugin.schema.json"}"#,
        );
        write(
            &store.join("one/skills/demo/SKILL.md"),
            "---\nname: demo\ndescription: Test Skill\n---\nExample",
        );
        write(
            &store.join("two/plugin.json"),
            r#"{"name":"not-an-agent-plugin"}"#,
        );
        write(
            &store.join("three/gemini-extension.json"),
            r#"{"name":"three"}"#,
        );
        let qwen = scan_extensions(None, "qwen-code", &store, &["plugin.json"]);
        assert_eq!(qwen.len(), 1);
        assert_eq!(
            (qwen[0].provider_id, qwen[0].assets[0].name.as_str()),
            ("qwen-code", "demo")
        );
        let gemini = scan_extensions(None, "gemini", &store, &["gemini-extension.json"]);
        assert_eq!(gemini.len(), 1);
        assert_eq!(
            (gemini[0].provider_id, gemini[0].name.as_str()),
            ("gemini", "three")
        );
    }

    #[test]
    fn installed_cache_scan_uses_only_registered_or_active_versions() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp_root(&temp);
        for version in ["1.0.0", "2.0.0", "10.0.0", "local"] {
            write(
                &store.join(format!(
                    "cache/market/example/{version}/.codex-plugin/plugin.json"
                )),
                &format!(r#"{{"name":"example","version":"{version}"}}"#),
            );
        }
        assert_eq!(
            scan_codex_cache(None, &store.join("cache"))[0].version,
            "local"
        );
        std::fs::remove_dir_all(store.join("cache/market/example/local")).unwrap();
        assert_eq!(
            scan_codex_cache(None, &store.join("cache"))[0].version,
            "10.0.0"
        );
        let installed = store.join("cache/market/buddy/1");
        write(
            &installed.join(".codebuddy-plugin/plugin.json"),
            r#"{"name":"buddy"}"#,
        );
        assert!(scan_codebuddy_cache(None, &store).is_empty());
        write(
            &store.join(INSTALLED_PLUGINS_FILE),
            &serde_json::json!({"plugins":{"buddy@market":[{"scope":"user", "installPath":installed}]}})
                .to_string(),
        );
        assert_eq!(
            scan_codebuddy_cache(None, &store)[0].provider_id,
            "codebuddy-code"
        );
    }

    #[test]
    fn codebuddy_global_inventory_never_adopts_other_project() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp_root(&temp);
        let root = store.join("cache/fixture");
        write(
            &root.join(".codebuddy-plugin/plugin.json"),
            r#"{"name":"fixture"}"#,
        );
        write(
            &store.join(INSTALLED_PLUGINS_FILE),
            &serde_json::json!({"plugins":{"fixture":[
                {"installPath":root, "scope":"project", "projectPath":store}
            ]}})
            .to_string(),
        );
        assert!(
            scan_codebuddy_cache(None, &store).is_empty(),
            "project registration leaked into global inventory"
        );
    }

    #[test]
    fn codebuddy_custom_assets_replace_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp_root(&temp);
        let root = store.join("cache/fixture");
        write(
            &root.join(".codebuddy-plugin/plugin.json"),
            r#"{"name":"fixture","skills":"./custom/","agents":["./roles/review.md"]}"#,
        );
        write(&root.join("skills/obsolete/SKILL.md"), "obsolete");
        write(
            &root.join("custom/probe/SKILL.md"),
            "---\nname: probe\ndescription: Test\n---\nProbe",
        );
        write(
            &root.join("roles/review.md"),
            "---\nname: review\ndescription: Review\n---\nReview",
        );
        write(
            &store.join(INSTALLED_PLUGINS_FILE),
            &serde_json::json!({"plugins":{"fixture":[
                {"installPath":root, "scope":"user"}
            ]}})
            .to_string(),
        );
        let rows = scan_codebuddy_cache(None, &store);
        assert_eq!(
            names(&rows[0].assets, ClaudePluginAssetKind::Skill),
            ["probe"]
        );
        assert_eq!(
            names(&rows[0].assets, ClaudePluginAssetKind::Agent),
            ["review"]
        );
    }

    /// 官方标准布局的样本 plugin。
    fn fixture_plugin(root: &Utf8Path) {
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"deploy-tools","displayName":"Deploy Tools","version":"1.2.0","description":"Deployment tooling"}"#,
        );
        write(
            &root.join("skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Run a deployment\n---\nDeploy steps",
        );
        write(
            &root.join("skills/review/SKILL.md"),
            "---\ndescription: Review a deployment\n---\nReview steps",
        );
        write(
            &root.join("commands/status.md"),
            "---\ndescription: Show deployment status\n---\nStatus body",
        );
        write(&root.join("commands/about.md"), "About body");
        write(
            &root.join("agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews changes\ntools: Read\n---\nYou review changes.",
        );
        write(
            &root.join("agents/CI/smoke.md"),
            "---\ndescription: Smoke tests\n---\nSmoke agent",
        );
        write(&root.join("hooks/hooks.json"), "{}");
        write(&root.join(".mcp.json"), "{}");
    }

    fn names(assets: &[ClaudePluginAsset], kind: ClaudePluginAssetKind) -> Vec<String> {
        assets
            .iter()
            .filter(|asset| asset.kind == kind)
            .map(|asset| asset.name.clone())
            .collect()
    }

    fn plugin<'a>(plugins: &'a [InstalledPlugin], name: &str) -> &'a InstalledPlugin {
        plugins
            .iter()
            .find(|plugin| plugin.name == name)
            .unwrap_or_else(|| panic!("plugin `{name}` not found"))
    }

    #[test]
    fn standard_layout_lists_skills_commands_and_agents() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp).join("deploy-tools");
        fixture_plugin(&root);

        let plugin = scan_plugin_root(&root, SkillSource::Global);

        assert_eq!(plugin.name, "deploy-tools");
        assert_eq!(plugin.display_name, "Deploy Tools");
        assert_eq!(plugin.version, "1.2.0");
        assert_eq!(plugin.description, "Deployment tooling");
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Skill),
            ["deploy", "review"]
        );
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Command),
            ["about", "status"]
        );
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Agent),
            ["CI/smoke", "reviewer"]
        );
        let reviewer = plugin
            .assets
            .iter()
            .find(|asset| asset.name == "reviewer")
            .unwrap();
        assert_eq!(reviewer.description, "Reviews changes");
        assert_eq!(
            reviewer.path.as_deref(),
            Some(root.join("agents").join("reviewer.md").to_string()).as_deref()
        );
        assert!(plugin.has_hooks);
        assert!(plugin.has_mcp_servers);
    }

    #[test]
    fn selected_project_inventory_contains_only_the_requested_assets() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp_root(&temp);
        for name in ["first", "second"] {
            fixture_plugin(&project.join(".claude/skills").join(name));
        }
        let listed = scan_project_plugins(&project);
        let id = &listed[0].assets[0].asset_id;
        assert_ne!(id, &listed[1].assets[0].asset_id);
        let matched = scan_selected_plugins(Some(&project), [id.as_str()]);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].assets.len(), 1);
        assert_eq!(matched[0].assets[0].asset_id, *id);
        let json = serde_json::to_value(&matched[0]).unwrap();
        assert!(json.get("installPath").is_none());
        let asset = &json["assets"][0];
        assert_eq!(asset["assetId"], id.as_str());
        assert!(asset.get("path").is_none() && asset.get("content").is_none());
    }

    #[test]
    fn manifest_commands_replace_the_default_directory_and_accept_inline_content() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp).join("deploy-tools");
        fixture_plugin(&root);
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"deploy-tools","commands":{"status":{"source":"./commands/status.md"},"about":{"content":"Inline about","description":"Inline description"}}}"#,
        );
        write(&root.join("commands/legacy.md"), "Legacy body");

        let plugin = scan_plugin_root(&root, SkillSource::Global);
        let commands: Vec<_> = plugin
            .assets
            .iter()
            .filter(|asset| asset.kind == ClaudePluginAssetKind::Command)
            .collect();

        // 清单声明替换默认目录：legacy.md 不再是 command。
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Command),
            ["about", "status"]
        );
        let status = commands
            .iter()
            .find(|asset| asset.name == "status")
            .unwrap();
        assert_eq!(status.description, "Show deployment status");
        assert!(status.content.is_none());
        let about = commands.iter().find(|asset| asset.name == "about").unwrap();
        assert_eq!(about.content.as_deref(), Some("Inline about"));
        assert!(about.path.is_none());
        assert_eq!(about.description, "Inline description");
        // skills / agents 仍按默认目录解析。
        assert_eq!(names(&plugin.assets, ClaudePluginAssetKind::Agent).len(), 2);
    }

    #[test]
    fn manifest_skills_add_directories_and_agents_replace_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp).join("deploy-tools");
        fixture_plugin(&root);
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"deploy-tools","skills":["./extra-skills/"],"agents":"./custom-agents/auditor.md"}"#,
        );
        write(
            &root.join("extra-skills/SKILL.md"),
            "---\ndescription: One extra skill\n---\nExtra body",
        );
        write(
            &root.join("custom-agents/auditor.md"),
            "---\ndescription: Audits releases\n---\nAuditor body",
        );

        let plugin = scan_plugin_root(&root, SkillSource::Global);

        // skills 是追加：默认目录保留，额外目录本身是一个 skill。
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Skill),
            ["deploy", "extra-skills", "review"]
        );
        // agents 是替换：默认 agents/ 不再解析。
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Agent),
            ["auditor"]
        );
    }

    #[test]
    fn paths_outside_the_plugin_root_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp_root(&temp);
        let root = base.join("plugin");
        write(&root.join("commands/inside.md"), "Inside body");
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"plugin","skills":["../outside-skills","/abs-skills"],"agents":["./agents/../../outside-agent.md"]}"#,
        );
        write(&base.join("outside-agent.md"), "Outside agent");

        let plugin = scan_plugin_root(&root, SkillSource::Global);

        assert!(names(&plugin.assets, ClaudePluginAssetKind::Skill).is_empty());
        assert!(names(&plugin.assets, ClaudePluginAssetKind::Agent).is_empty());
        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Command),
            ["inside"]
        );
    }

    #[test]
    fn root_skill_file_without_skills_directory_is_a_single_skill() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp).join("solo");
        write(
            &root.join("SKILL.md"),
            "---\ndescription: Does one thing\n---\nSolo body",
        );
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"solo"}"#,
        );

        let plugin = scan_plugin_root(&root, SkillSource::Global);

        assert_eq!(
            names(&plugin.assets, ClaudePluginAssetKind::Skill),
            ["solo"]
        );
        assert!(!plugin.has_hooks);
        assert!(!plugin.has_mcp_servers);
    }

    #[test]
    fn synced_layout_only_selection_is_distinct_from_a_lost_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp_root(&temp);
        let root = store.join("synced/demo");
        write(&root.join("commands/private.md"), "not declared");
        write(&root.join("public/check.md"), "declared");
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"commands":"public"}"#,
        );
        let selected = scan_claude_plugins(&store, &store, None).remove(0);
        assert_eq!(selected.assets[0].name, "check");
        std::fs::remove_dir_all(root.join(".claude-plugin")).unwrap();
        let resolve = |id: &str| {
            let budget = PackageBudget::new(true);
            let excluded = BTreeSet::new();
            let filter = BTreeMap::from([(
                id,
                AssetSelection::Material {
                    selected: MaterialSelection::Package {
                        excluded: &excluded,
                    },
                    budget: &budget,
                },
            )]);
            scan_claude_plugins_filtered(&store, &store, None, Some(&filter))
        };
        assert!(resolve(&selected.plugin_id).is_empty());
        let plain = scan_claude_plugins(&store, &store, None).remove(0);
        assert_eq!(resolve(&plain.plugin_id)[0].assets[0].name, "private");
    }

    #[test]
    fn broken_manifest_is_not_an_invitation_to_the_default_layout() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp).join("plain");
        write(&root.join(".claude-plugin/plugin.json"), "{ broken");
        write(
            &root.join("skills/only/SKILL.md"),
            "---\ndescription: Only skill\n---\nBody",
        );

        let plugin = scan_plugin_root(&root, SkillSource::Global);

        assert_eq!(plugin.name, "plain");
        assert_eq!(plugin.display_name, "plain");
        assert!(plugin.unavailable);
        assert!(plugin.assets.is_empty());
    }

    #[test]
    fn plugins_root_honors_the_official_override_variable() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp_root(&temp);

        assert_eq!(
            claude_plugins_root_with_override(&home, Some(" /custom/plugins ")),
            Utf8PathBuf::from("/custom/plugins")
        );
        assert_eq!(
            claude_plugins_root_with_override(&home, Some("   ")),
            home.join(".claude").join("plugins")
        );
        assert_eq!(
            claude_plugins_root_with_override(&home, None),
            home.join(".claude").join("plugins")
        );
    }

    #[test]
    fn discovers_installed_synced_and_skills_directory_plugins() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp_root(&temp);
        let plugins_root = base.join("plugins");
        let home = base.join("home");
        let project = base.join("project");

        // installed_plugins.json v2：同一注册安装出现多次只解析一次。
        let installed = base.join("cache/acme/deploy-tools/1.2.0");
        fixture_plugin(&installed);
        write(
            &plugins_root.join("installed_plugins.json"),
            &serde_json::json!({
                "version": 2,
                "plugins": {
                    "deploy-tools@acme": [
                        {"scope": "user", "installPath": installed.as_str(), "version": "1.2.0"},
                        {"scope": "user", "installPath": installed.as_str(), "version": "1.2.0"}
                    ]
                }
            })
            .to_string(),
        );
        // synced/<plugin>/<version>/：版本号目录不是 plugin 名。
        write(
            &plugins_root.join("synced/synced-plugin/3.0.0/skills/one/SKILL.md"),
            "---\ndescription: Synced skill\n---\nBody",
        );
        // skills 目录 plugin：用户级与项目级各一个。
        write(
            &home.join(".claude/skills/sd-plugin/.claude-plugin/plugin.json"),
            r#"{"name":"sd-plugin"}"#,
        );
        write(
            &home.join(".claude/skills/sd-plugin/skills/a/SKILL.md"),
            "---\ndescription: A\n---\nA body",
        );
        write(
            &project.join(".claude/skills/proj-plugin/.claude-plugin/plugin.json"),
            r#"{"name":"proj-plugin"}"#,
        );
        write(
            &project.join(".claude/skills/proj-plugin/agents/p.md"),
            "---\ndescription: P\n---\nP body",
        );

        let plugins = scan_claude_plugins(&plugins_root, &home, Some(&project));
        let listed: Vec<&str> = plugins.iter().map(|plugin| plugin.name.as_str()).collect();

        assert_eq!(
            listed,
            ["deploy-tools", "proj-plugin", "sd-plugin", "synced-plugin"]
        );
        assert_eq!(
            plugin(&plugins, "deploy-tools").install_path,
            installed.to_string()
        );
        assert_eq!(
            plugin(&plugins, "synced-plugin").source,
            SkillSource::Global
        );
        assert_eq!(
            names(
                &plugin(&plugins, "synced-plugin").assets,
                ClaudePluginAssetKind::Skill
            ),
            ["one"]
        );
        assert_eq!(plugin(&plugins, "sd-plugin").source, SkillSource::Global);
        assert_eq!(plugin(&plugins, "proj-plugin").source, SkillSource::Project);
        assert_eq!(
            names(
                &plugin(&plugins, "proj-plugin").assets,
                ClaudePluginAssetKind::Agent
            ),
            ["p"]
        );
    }

    #[test]
    fn unrecognized_registry_layout_does_not_establish_scope() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp_root(&temp);
        let plugins_root = base.join("plugins");
        let legacy = base.join("cache/legacy/1.0.0");
        write(&legacy.join("commands/run.md"), "Run body");
        write(
            &plugins_root.join("installed_plugins.json"),
            &serde_json::json!([
                {"projectPath": "/p", "plugins": [{"installPath": legacy.as_str()}]}
            ])
            .to_string(),
        );

        let plugins = scan_claude_plugins(&plugins_root, &base, None);

        assert!(plugins.is_empty());
    }
}
