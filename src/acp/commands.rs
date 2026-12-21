use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use camino::Utf8Path;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{
    AgentSkillDirectoryPolicy, GOLD_BAND_DIR_NAME, ManagedAgentConfig, ManagedAgentId,
    SKILL_FILE_NAME, SkillSource,
};
use crate::skill::{inventory_skill_root, read_inventory_meta};
use crate::storage::project_id_for_workspace;

#[cfg(windows)]
mod skill_changes;

pub const MAX_COMMANDS_PER_CATALOG: usize = 512;

/// Evidence from the Agent, separate from the identity of a local document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReportedSkill {
    Dollar,
    Namespaced,
    Slash,
    Project,
    User,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpCommandItem {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
    /// Scope-relative identity of a discovered document. Never accepted as an OS path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_skill: Option<ReportedSkill>,
}

impl AcpCommandItem {
    fn reference(&self) -> String {
        match &self.skill_source {
            Some(source) => format!("{}@{source}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpCommandCatalog {
    pub agent_type: String,
    pub project_id: String,
    /// 原始 ACP 命令。`None` 仅用于兼容尚未保存该字段的旧目录文件；
    /// `Some(Vec::new())` 表示 Agent 已明确返回空列表。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_commands: Option<Vec<AcpCommandItem>>,
    /// 查询时返回的瞬时 Skill 投影；持久目录不保存该字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_commands: Option<Vec<AcpCommandItem>>,
    pub commands: Vec<AcpCommandItem>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeSkillRoot {
    base: PathBuf,
    source_prefix: String,
    modified: Option<std::time::SystemTime>,
    path: PathBuf,
    source: SkillSource,
    agent_source: String,
    directory_priority: usize,
    root_priority: usize,
}

#[derive(Debug)]
struct NativeSkillCommandCandidate {
    command: AcpCommandItem,
    file: PathBuf,
    directory_priority: usize,
    link_priority: usize,
    root_priority: usize,
    path_key: PathBuf,
    ambiguous: bool,
}

// Root timestamps alone miss edits inside existing folders. Validate the
// bounded metadata snapshot outside the cache lock, never cache file bodies.
#[derive(PartialEq, Eq)]
struct SkillStamp {
    modified: std::time::SystemTime,
    len: u64,
    is_file: bool,
}

impl SkillStamp {
    fn read(path: &Path) -> Option<Self> {
        let meta = path.symlink_metadata().ok()?;
        Some(Self {
            modified: meta.modified().ok()?,
            len: meta.len(),
            is_file: meta.is_file(),
        })
    }
}

#[derive(Default)]
struct SkillValidation {
    stamps: Vec<(PathBuf, SkillStamp)>,
    incomplete: bool,
    over_budget: bool,
    skip_menu: bool,
    #[cfg(windows)]
    watches: Option<Vec<skill_changes::DirectoryChange>>,
}

impl SkillValidation {
    fn observe(&mut self, path: PathBuf) {
        if self.stamps.len() >= MAX_COMMANDS_PER_CATALOG {
            self.over_budget = true;
        } else if let Some(stamp) = SkillStamp::read(&path) {
            self.stamps.push((path, stamp));
        } else {
            self.incomplete = true;
        }
    }

    // A tree notification invalidates menu metadata even on a same-size edit.
    // Without a watcher we can only validate a complete set of stamps.
    fn tree_unchanged(&self) -> Option<bool> {
        #[cfg(windows)]
        if let Some(watches) = &self.watches {
            return Some(
                watches
                    .iter()
                    .all(skill_changes::DirectoryChange::unchanged),
            );
        }
        None
    }

    fn stamps_match(&self, selected: &[PathBuf]) -> bool {
        self.stamps.iter().all(|(path, stamp)| {
            selected.contains(path) || SkillStamp::read(path).as_ref() == Some(stamp)
        })
    }

    fn menu_unchanged(&self) -> bool {
        self.tree_unchanged()
            .unwrap_or_else(|| !self.over_budget && self.stamps_match(&[]))
    }
}

struct SkillLocations {
    roots: Vec<NativeSkillRoot>,
    // Same bounded discovery as the selection index. Only menu metadata is
    // reusable. A send always reopens and validates each selected document.
    commands: Option<Vec<AcpCommandItem>>,
    paths: BTreeMap<String, (usize, PathBuf, bool)>,
    validation: SkillValidation,
}
const MAX_SKILL_CATALOGS: usize = 8;
#[cfg(test)]
thread_local! {
    static SKILL_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
static SKILL_LOCATIONS: Mutex<VecDeque<Arc<SkillLocations>>> = Mutex::new(VecDeque::new());

fn cached_locations(roots: &[NativeSkillRoot]) -> Option<Arc<SkillLocations>> {
    SKILL_LOCATIONS
        .lock()
        .ok()?
        .iter()
        .find(|entry| entry.roots == roots)
        .cloned()
}

fn selected_locations(
    roots: &[NativeSkillRoot],
    names: &[String],
) -> Option<Vec<(usize, PathBuf, bool)>> {
    let catalog = cached_locations(roots)?;
    let locations = names
        .iter()
        .map(|name| catalog.paths.get(name).cloned())
        .collect::<Option<Vec<_>>>()?;
    // An incomplete index already forces explicit document delivery. Otherwise
    // check siblings on change. Selected files are always reopened below.
    let validation = &catalog.validation;
    if validation.incomplete || validation.over_budget || validation.tree_unchanged() == Some(true)
    {
        return Some(locations);
    }
    let selected: Vec<_> = locations
        .iter()
        .map(|(_, path, _)| path.join(SKILL_FILE_NAME))
        .collect();
    validation.stamps_match(&selected).then_some(locations)
}

fn remember_locations(
    roots: &[NativeSkillRoot],
    candidates: &[NativeSkillCommandCandidate],
    validation: SkillValidation,
) {
    let mut paths = BTreeMap::new();
    for candidate in candidates {
        paths
            .entry(candidate.command.reference())
            .or_insert_with(|| {
                (
                    candidate.root_priority,
                    candidate.path_key.clone(),
                    candidate.ambiguous,
                )
            });
        if paths.len() == MAX_COMMANDS_PER_CATALOG {
            break;
        }
    }
    // External links can be retargeted or lose authorization independently
    // of this root. Never serve a directory listing from an incomplete scan.
    let commands = (!validation.skip_menu && !validation.incomplete).then(|| {
        candidates
            .iter()
            .take(MAX_COMMANDS_PER_CATALOG)
            .map(|item| item.command.clone())
            .collect()
    });
    let catalog = Arc::new(SkillLocations {
        roots: roots.to_vec(),
        commands,
        paths,
        validation,
    });
    if let Ok(mut catalogs) = SKILL_LOCATIONS.lock() {
        let replaced = catalogs
            .iter()
            .position(|entry| entry.roots == roots)
            .and_then(|index| catalogs.remove(index));
        catalogs.push_front(catalog);
        let evicted = (catalogs.len() > MAX_SKILL_CATALOGS).then(|| catalogs.pop_back());
        drop(catalogs);
        // Directory notification handles are closed outside the registry lock.
        drop((replaced, evicted));
    }
}

pub fn project_id(workspace: &Utf8Path) -> String {
    project_id_for_workspace(workspace)
}

fn project_skill_prefix(project_id: &str) -> String {
    // The ID includes a readable path slug. Only carry its opaque fingerprint
    // in copied text, history and prompts that may leave this machine.
    let digest = blake3::hash(project_id.as_bytes()).to_hex();
    format!("project:{}", &digest[..32])
}

pub fn catalog_key(agent_type: &str, project_id: &str) -> String {
    format!("{}\n{}", agent_type.trim(), project_id.trim())
}

pub fn parse_available_commands(update: &Value) -> Option<Vec<AcpCommandItem>> {
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("available_commands_update") {
        return None;
    }
    let commands = update.get("availableCommands")?.as_array()?;
    let mut names = BTreeSet::new();
    let parsed = commands
        .iter()
        .filter_map(parse_command)
        .filter(|command| names.insert((command.name.to_ascii_lowercase(), command.reported_skill)))
        .take(MAX_COMMANDS_PER_CATALOG)
        .collect();
    Some(parsed)
}

pub fn scan_native_skill_commands(
    policy: &AgentSkillDirectoryPolicy,
    workspace: &Utf8Path,
    configured_agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
) -> Vec<AcpCommandItem> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    merge_native_skill_commands_at_home(policy, workspace, &home, Vec::new(), configured_agents)
}

pub fn merge_command_sources(
    preferred: Vec<AcpCommandItem>,
    fallback: Vec<AcpCommandItem>,
) -> Vec<AcpCommandItem> {
    let mut merged = Vec::new();
    let mut native_names = BTreeSet::new();
    let mut sources = BTreeSet::new();
    for command in preferred.into_iter().chain(fallback) {
        if merged.len() >= MAX_COMMANDS_PER_CATALOG {
            break;
        }
        let name = command.name.to_ascii_lowercase();
        let include = match &command.skill_source {
            Some(source) => sources.insert(source.clone()),
            None => native_names.insert((name, command.reported_skill)),
        };
        if include {
            merged.push(command);
        }
    }
    merged
}

fn merge_native_skill_commands_at_home(
    policy: &AgentSkillDirectoryPolicy,
    workspace: &Utf8Path,
    home: &Path,
    commands: Vec<AcpCommandItem>,
    configured_agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
) -> Vec<AcpCommandItem> {
    let roots = native_skill_roots(policy, workspace, home, None);
    if let Some(catalog) = cached_locations(&roots)
        && let Some(items) = &catalog.commands
        && catalog.validation.menu_unchanged()
    {
        return merge_command_sources(commands, items.clone());
    }
    let candidates = native_skill_candidates(roots, workspace, home, configured_agents, None);
    merge_command_sources(
        commands,
        candidates.into_iter().map(|item| item.command).collect(),
    )
}

fn native_skill_candidates(
    roots: Vec<NativeSkillRoot>,
    workspace: &Utf8Path,
    home: &Path,
    configured_agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
    selected: Option<&[String]>,
) -> Vec<NativeSkillCommandCandidate> {
    // Enumerate only the receiver's roots. An explicit sync can target an inventory leaf
    // owned by *another* configured agent, but does not expose that agent's other Skills.
    let allowed = |source, base: &Path| -> BTreeSet<PathBuf> {
        let mut names = BTreeSet::from([GOLD_BAND_DIR_NAME.to_string()]);
        for cfg in configured_agents.values() {
            let policy = cfg.skill_directory_policy();
            if let Some(scope) = policy.for_source(source) {
                names.extend(scope.read_dir_names.iter().cloned());
            }
        }
        roots
            .iter()
            .filter(|r| r.source == source)
            .map(|r| r.path.clone())
            .chain(
                names
                    .into_iter()
                    .filter_map(|name| inventory_skill_root(base, &name, source)),
            )
            .collect()
    };
    let global = LazyCell::new(|| allowed(SkillSource::Global, home));
    let project = LazyCell::new(|| allowed(SkillSource::Project, workspace.as_std_path()));
    let allows_link = |root: &NativeSkillRoot, parent: &Path| {
        if root.source == SkillSource::Global {
            global.contains(parent)
        } else {
            project.contains(parent)
        }
    };
    if let Some(names) = selected
        && let Some(locations) = selected_locations(&roots, names)
    {
        let resolved: Option<Vec<_>> = locations
            .iter()
            .zip(names)
            .map(|((priority, path, ambiguous), name)| {
                let root = roots.iter().find(|r| r.root_priority == *priority)?;
                let parent = path.parent()?;
                if parent != root.path
                    && (parent.parent() != Some(root.path.as_path())
                        || is_link_path(parent)
                        || !is_namespace(parent))
                {
                    return None;
                }
                let mut entry =
                    native_skill_leaf(root, path, is_link_path(path), &|p| allows_link(root, p))?;
                entry.ambiguous = *ambiguous;
                (entry.command.reference() == *name).then_some(entry)
            })
            .collect();
        if let Some(entries) = resolved {
            return entries;
        }
    }
    // Discovery, cold queue replay or changed locations. A synced link and its
    // original document represent one choice, independent of discovery order.
    let mut skill_commands = Vec::new();
    let mut validation = SkillValidation {
        // Arm before discovery so an edit during enumeration cannot be missed.
        #[cfg(windows)]
        watches: roots
            .iter()
            .map(|root| skill_changes::DirectoryChange::new(&root.path))
            .collect(),
        ..Default::default()
    };
    for root in &roots {
        scan_native_skill_root(
            root,
            &root.path,
            &|p| allows_link(root, p),
            true,
            &mut skill_commands,
            &mut validation,
        );
    }
    skill_commands.sort_by(native_skill_candidate_order);
    let mut files = BTreeSet::new();
    skill_commands.retain(|entry| files.insert(entry.file.clone()));
    // Preserve same-name conflicts even on a warm lookup that only reopens selected files.
    for group in
        skill_commands.chunk_by_mut(|a, b| a.command.name.eq_ignore_ascii_case(&b.command.name))
    {
        if group.len() > 1 {
            for entry in group {
                entry.ambiguous = true;
            }
        }
    }
    // If uniqueness cannot be revalidated within the catalog budget, retain
    // exact locations only. The ACP projection will send the selected document.
    validation.incomplete |= roots.iter().any(|r| r.modified.is_none());
    if validation.incomplete || validation.over_budget {
        for entry in &mut skill_commands {
            entry.ambiguous = true;
        }
    }
    remember_locations(&roots, &skill_commands, validation);
    skill_commands
}

/// Validated snapshot for one turn. Only the ACP projection decides whether a
/// document needs to be sent. Keep filesystem paths out of the request and history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnSkill {
    pub(crate) reference: String,
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) ambiguous: bool,
    pub(crate) content: String,
}
const MAX_INLINE_SKILLS: usize = 32;

#[derive(Debug)]
pub enum InlineSkillError {
    Unavailable(String),
    LimitExceeded,
}

impl InlineSkillError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "conversation.skill-unavailable",
            Self::LimitExceeded => "conversation.skill-limit-exceeded",
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Self::Unavailable(name) => serde_json::json!({ "name": name }),
            Self::LimitExceeded => serde_json::json!({}),
        }
    }
}

impl std::fmt::Display for InlineSkillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(name) => write!(f, "{}: {name}", self.code()),
            Self::LimitExceeded => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for InlineSkillError {}

pub(crate) fn resolve_turn_skills(
    mode: crate::provider::UserPromptRenderMode,
    task: &crate::provider::TaskPromptInput,
    input: Option<&crate::provider::ConversationPromptInput>,
    provider: Option<&str>,
    workspace: &Utf8Path,
    task_project_id: &str,
    agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
) -> anyhow::Result<Vec<TurnSkill>> {
    if mode.is_artifact_control() {
        return Ok(Vec::new());
    }
    if mode == crate::provider::UserPromptRenderMode::RequirementTask {
        // The home composer selected against the owning project, before the
        // run's worktree existed. Only read files in the execution directory.
        return resolve_inline_skills(
            &task.inline_skills,
            provider,
            workspace,
            agents,
            Some(task_project_id),
        );
    }
    // Session follow-ups use the catalog of the actual provider cwd.
    let references = input
        .map(|i| inline_skill_references(&i.display_text))
        .unwrap_or_default();
    resolve_inline_skills(&references, provider, workspace, agents, None)
}

fn skill_reference_name(reference: &str) -> Option<&str> {
    let name = match reference.split_once('@') {
        Some((_, source)) if source.is_empty() || source.contains(['〔', '〕', '\n', '\r']) => {
            return None;
        }
        Some((name, _)) => name,
        None => reference,
    };
    (!name.is_empty() && name.chars().all(is_command_char)).then_some(name)
}

pub(crate) fn inline_skill_references(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    for tail in text.split("〔✦").skip(1) {
        if let Some((name, _)) = tail.split_once('〕')
            && skill_reference_name(name).is_some()
            && seen.insert(name)
        {
            names.push(name.to_owned());
            if names.len() > MAX_INLINE_SKILLS {
                break;
            }
        }
    }
    names
}

pub(crate) fn inline_skill_label_text(text: &str) -> std::borrow::Cow<'_, str> {
    let mut parts = text.split("〔✦");
    let first = parts.next().unwrap_or_default();
    if first.len() == text.len() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut label = first.to_owned();
    for tail in parts {
        if let Some((reference, rest)) = tail.split_once('〕')
            && let Some(name) = skill_reference_name(reference)
        {
            label.push_str(name);
            label.push_str(rest);
        } else {
            label.push_str("〔✦");
            label.push_str(tail);
        }
    }
    std::borrow::Cow::Owned(label)
}

/// Resolve explicit inline references through the receiving agent's own catalog, never a client path.
pub(crate) fn resolve_inline_skills(
    names: &[String],
    provider: Option<&str>,
    workspace: &Utf8Path,
    agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
    authoring_project: Option<&str>,
) -> anyhow::Result<Vec<TurnSkill>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    anyhow::ensure!(
        names.len() <= MAX_INLINE_SKILLS,
        InlineSkillError::LimitExceeded
    );
    let unavailable = || {
        InlineSkillError::Unavailable(
            skill_reference_name(&names[0])
                .unwrap_or(&names[0])
                .to_owned(),
        )
    };
    let id = provider
        .and_then(|value| value.parse::<ManagedAgentId>().ok())
        .ok_or_else(unavailable)?;
    let config = agents.get(&id).ok_or_else(unavailable)?;
    let home = dirs::home_dir().ok_or_else(unavailable)?;
    resolve_skill_documents(
        names,
        native_skill_candidates(
            native_skill_roots(
                &config.skill_directory_policy(),
                workspace,
                &home,
                authoring_project,
            ),
            workspace,
            &home,
            agents,
            Some(names),
        ),
    )
}

fn resolve_skill_documents(
    names: &[String],
    candidates: Vec<NativeSkillCommandCandidate>,
) -> anyhow::Result<Vec<TurnSkill>> {
    use std::io::Read;
    const MAX_SKILL_CONTEXT_BYTES: u64 = 128 * 1024;
    let mut budget = MAX_SKILL_CONTEXT_BYTES;
    let mut by_reference = BTreeMap::new();
    let mut by_name = BTreeMap::new();
    for candidate in &candidates {
        by_reference.insert(candidate.command.reference(), candidate);
        by_name
            .entry(candidate.command.name.as_str())
            .and_modify(|file| *file = None)
            .or_insert(Some(candidate));
    }
    let mut seen = BTreeSet::new();
    let mut sections = Vec::new();
    for reference in names {
        let name = skill_reference_name(reference).unwrap_or(reference);
        let unavailable = || InlineSkillError::Unavailable(name.to_owned());
        // A bare name is only resolvable when unique in a fresh discovery.
        let selected = if name == reference {
            by_name.get(name).copied().flatten()
        } else {
            by_reference.get(reference).copied()
        }
        .ok_or_else(unavailable)?;
        let file = &selected.file;
        if !seen.insert(file) {
            continue;
        }
        let mut bytes = Vec::new();
        fs::File::open(file)
            .map_err(|_| unavailable())?
            .take(budget + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable())?;
        budget = budget
            .checked_sub(bytes.len() as u64)
            .ok_or(InlineSkillError::LimitExceeded)?;
        let content = String::from_utf8(bytes).map_err(|_| unavailable())?;
        sections.push(TurnSkill {
            reference: reference.clone(),
            name: name.to_owned(),
            source: selected
                .command
                .skill_source
                .clone()
                .ok_or_else(unavailable)?,
            ambiguous: selected.ambiguous,
            content,
        });
    }
    Ok(sections)
}

fn native_skill_roots(
    policy: &AgentSkillDirectoryPolicy,
    workspace: &Utf8Path,
    home: &Path,
    authoring_project: Option<&str>,
) -> Vec<NativeSkillRoot> {
    let project_prefix = LazyCell::new(|| match authoring_project {
        Some(owner) => project_skill_prefix(owner),
        None => project_skill_prefix(&project_id(workspace)),
    });
    let workspace = workspace.as_std_path();
    let mut roots = Vec::new();
    let mut seen = BTreeSet::new();
    let global_base = LazyCell::new(|| home.canonicalize().ok());
    let project_base = LazyCell::new(|| workspace.canonicalize().ok());
    let max_directory_count = policy
        .global
        .read_dir_names
        .len()
        .max(policy.project.read_dir_names.len());
    for directory_priority in 0..max_directory_count {
        for (scope_priority, (scope, base, source)) in [
            (&policy.global, home, SkillSource::Global),
            (&policy.project, workspace, SkillSource::Project),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(dir_name) = scope.read_dir_names.get(directory_priority) else {
                continue;
            };
            let Some(root) = inventory_skill_root(base, dir_name, source) else {
                continue;
            };
            if seen.insert(root.clone()) {
                let base = if source == SkillSource::Global {
                    &*global_base
                } else {
                    &*project_base
                };
                let Some(base) = base else { continue };
                roots.push(NativeSkillRoot {
                    base: base.clone(),
                    source_prefix: if source == SkillSource::Global {
                        "~".into()
                    } else {
                        (*project_prefix).clone()
                    },
                    modified: root.metadata().and_then(|m| m.modified()).ok(),
                    path: root,
                    source,
                    agent_source: dir_name.clone(),
                    directory_priority,
                    root_priority: directory_priority * 2 + scope_priority,
                });
            }
        }
    }
    roots
}

fn scan_native_skill_root(
    root: &NativeSkillRoot,
    parent: &Path,
    allows_link: &impl Fn(&Path) -> bool,
    allow_namespace: bool,
    commands: &mut Vec<NativeSkillCommandCandidate>,
    validation: &mut SkillValidation,
) {
    #[cfg(test)]
    SKILL_SCANS.with(|count| count.set(count.get() + 1));
    let Ok(entries) = fs::read_dir(parent) else {
        validation.incomplete = true;
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            validation.incomplete = true;
            continue;
        };
        let path = entry.path();
        let is_link = is_link_path(&path);
        if !is_link {
            if !entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                continue;
            }
            if is_namespace(&path) {
                // An empty folder may become a leaf or gain a nested Skill.
                validation.observe(path.clone());
                if allow_namespace {
                    scan_native_skill_root(root, &path, allows_link, false, commands, validation);
                }
                continue;
            }
            validation.observe(path.join(SKILL_FILE_NAME));
        }
        if let Some(candidate) = native_skill_leaf(root, &path, is_link, allows_link) {
            if is_link {
                validation.skip_menu = true;
                // A synchronized target may live outside the watched tree.
                #[cfg(windows)]
                {
                    validation.watches = None;
                }
                validation.observe(candidate.file.clone());
            }
            commands.push(candidate);
        } else if is_link {
            // A currently unavailable link can later become a competing source.
            validation.incomplete = true;
        } else {
            // A transient read failure is not a stable absence from the menu.
            validation.skip_menu = true;
        }
    }
}

fn is_namespace(dir: &Path) -> bool {
    dir.join(SKILL_FILE_NAME)
        .symlink_metadata()
        .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
}

fn native_skill_leaf(
    root: &NativeSkillRoot,
    path: &Path,
    is_link: bool,
    allows_link: &impl Fn(&Path) -> bool,
) -> Option<NativeSkillCommandCandidate> {
    let file = if is_link {
        let target = path.canonicalize().ok()?;
        if !allows_link(target.parent()?) {
            return None;
        }
        target.join(SKILL_FILE_NAME)
    } else {
        path.join(SKILL_FILE_NAME)
    };
    let directory = file.parent()?;
    let meta = read_inventory_meta(
        &file,
        directory.file_name()?.to_str()?,
        root.source,
        &path.to_string_lossy(),
        &root.agent_source,
        false,
    )
    .ok()?;
    let name = meta.name.trim().trim_start_matches('/').trim();
    if name.is_empty() || !name.chars().all(is_command_char) {
        return None;
    }
    let source = match directory.strip_prefix(&root.base) {
        Ok(relative) => {
            let path = relative.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
            format!("{}/{path}", root.source_prefix)
        }
        // An absolute global root can be outside the home directory. Never put
        // the host's absolute path into message history or a provider request.
        Err(_) => {
            let dir = Utf8Path::from_path(directory)?;
            let id = crate::skill::forge_skill_asset_id(dir);
            format!("~/{}/{}", &id[..16], dir.file_name()?)
        }
    };
    let source = source
        .replace('%', "%25")
        .replace('〔', "%E3%80%94")
        .replace('〕', "%E3%80%95")
        .replace('\n', "%0A")
        .replace('\r', "%0D");
    Some(NativeSkillCommandCandidate {
        file,
        command: AcpCommandItem {
            name: name.to_owned(),
            description: meta.description,
            input_hint: None,
            skill_source: Some(source),
            reported_skill: None,
        },
        directory_priority: root.directory_priority,
        link_priority: usize::from(is_link),
        root_priority: root.root_priority,
        path_key: path.to_owned(),
        ambiguous: false,
    })
}

fn is_link_path(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
        || path.read_link().is_ok()
}

fn native_skill_candidate_order(
    left: &NativeSkillCommandCandidate,
    right: &NativeSkillCommandCandidate,
) -> std::cmp::Ordering {
    left.command
        .name
        .to_ascii_lowercase()
        .cmp(&right.command.name.to_ascii_lowercase())
        .then_with(|| left.directory_priority.cmp(&right.directory_priority))
        .then_with(|| left.link_priority.cmp(&right.link_priority))
        .then_with(|| left.root_priority.cmp(&right.root_priority))
        .then_with(|| left.path_key.cmp(&right.path_key))
}

fn parse_command(value: &Value) -> Option<AcpCommandItem> {
    let name = value
        .get("name")
        .or_else(|| value.get("command"))
        .and_then(Value::as_str)?
        .trim()
        .trim_start_matches('/')
        .trim();
    let meta = &value["_meta"];
    let (name, mut reported_skill) = if let Some(name) = name.strip_prefix('$') {
        (name, Some(ReportedSkill::Dollar))
    } else if let Some(name) = name.strip_prefix("skill:") {
        (name, Some(ReportedSkill::Namespaced))
    } else if meta["type"] == "skill" || meta["isSkill"] == true || meta["commandType"] == "Skill" {
        let kind = match meta["source"].as_str() {
            Some("user") => ReportedSkill::User,
            Some("project") => ReportedSkill::Project,
            _ => ReportedSkill::Slash,
        };
        (name, Some(kind))
    } else {
        (name, None)
    };
    if reported_skill.is_some() && (meta["disabled"] == true || meta["enabled"] == false) {
        reported_skill = Some(ReportedSkill::Disabled);
    }
    if name.is_empty() || !name.chars().all(is_command_char) {
        return None;
    }
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let input_hint = value
        .get("inputHint")
        .or_else(|| value.get("hint"))
        .or_else(|| value.pointer("/input/hint"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|hint| !hint.is_empty())
        .map(str::to_string);
    Some(AcpCommandItem {
        name: name.to_string(),
        description,
        input_hint,
        skill_source: None,
        reported_skill,
    })
}

fn is_command_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '.' | '_' | ':' | '-')
}

/// A syntactically valid token can trigger discovery, but only the live session
/// can confirm it is executable. A path like "/tmp" alone is not evidence.
pub(super) fn prompt_slash_command(prompt: &crate::provider::PromptBundle) -> Option<&str> {
    prompt.display_text.as_deref().filter(|text| {
        prompt.turn_control_mode == crate::domain::TurnControlMode::NonRuntimeControlled
            && prompt.visibility != crate::provider::PromptVisibility::Hidden
            && slash_token(text).is_some()
    })
}

pub(crate) fn slash_token(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    let name = rest
        .split_once(char::is_whitespace)
        .map_or(rest, |(name, _)| name);
    (!name.is_empty() && name.chars().all(is_command_char)).then_some(name)
}

pub(crate) fn is_native_command(text: &str, available: Option<&[AcpCommandItem]>) -> bool {
    let Some(token) = slash_token(text) else {
        return false;
    };
    available.unwrap_or_default().iter().any(|item| {
        if item.skill_source.is_some() {
            return false;
        }
        match item.reported_skill {
            Some(ReportedSkill::Dollar | ReportedSkill::Disabled) => false,
            Some(ReportedSkill::Namespaced) => {
                token.split_once(':').is_some_and(|(prefix, name)| {
                    prefix.eq_ignore_ascii_case("skill") && name.eq_ignore_ascii_case(&item.name)
                })
            }
            _ => token.eq_ignore_ascii_case(&item.name),
        }
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, fs};

    use camino::Utf8Path;
    use serde_json::json;
    use tempfile::tempdir;

    use super::{
        AcpCommandCatalog, AcpCommandItem, NativeSkillCommandCandidate, catalog_key,
        merge_native_skill_commands_at_home, native_skill_candidate_order,
        parse_available_commands, project_id,
    };
    use crate::config::{AgentSkillDirectoryPolicy, AgentSkillDirectoryScopePolicy};

    fn shared_skill_policy(primary: &str, compatible: &[&str]) -> AgentSkillDirectoryPolicy {
        let scope = AgentSkillDirectoryScopePolicy {
            write_dir_names: vec![primary.to_string()],
            read_dir_names: std::iter::once(primary.to_string())
                .chain(compatible.iter().map(|directory| (*directory).to_string()))
                .collect(),
        };
        AgentSkillDirectoryPolicy {
            global: scope.clone(),
            project: scope,
        }
    }

    #[test]
    fn native_commands_require_a_complete_token_and_respect_the_session_catalog() {
        use super::is_native_command;
        let commands = parse_available_commands(&json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{"name":"compact","description":"Compact"}]
        }))
        .unwrap();
        for text in [
            "/compact",
            "/compact focus",
            "/COMPACT",
            "/compact 〔✦review〕",
        ] {
            assert!(!is_native_command(text, None));
            assert!(is_native_command(text, Some(&commands)));
        }
        for text in [
            "",
            "/",
            "see /compact",
            "/compact/foo",
            "/tmp is the directory",
            "/not-a-command plain text",
        ] {
            assert!(!is_native_command(text, None));
            assert!(!is_native_command(text, Some(&commands)));
        }
        assert!(!is_native_command("/compactly", Some(&commands)));
        assert!(!is_native_command("/compact", Some(&[])));
        let mut local = commands;
        local[0].skill_source = Some("./.claude/skills/compact".into());
        assert!(!is_native_command("/compact", Some(&local)));
    }

    #[test]
    fn composer_context_preserves_inline_skill_errors_on_first_send() {
        for (error, code, params) in [
            (
                super::InlineSkillError::Unavailable("review".into()),
                "conversation.skill-unavailable",
                json!({"name": "review"}),
            ),
            (
                super::InlineSkillError::LimitExceeded,
                "conversation.skill-limit-exceeded",
                json!({}),
            ),
        ] {
            let error = anyhow::Error::new(error).context("preparing turn");
            let info = crate::runtime_error::normalize_runtime_error(&error);
            assert_eq!(info.code.code, code);
            assert_eq!(info.params, params);
        }
    }

    fn composer_skill_fixture() -> (
        tempfile::TempDir,
        std::collections::BTreeMap<
            crate::config::ManagedAgentId,
            crate::config::ManagedAgentConfig,
        >,
    ) {
        let tmp = tempdir().unwrap();
        let mut config = crate::config::catalog_agent_default_config("claude-acp").unwrap();
        config.primary_agent_dir = None;
        config.project_primary_agent_dir = Some(".claude".into());
        config.compatible_agent_dirs.clear();
        (
            tmp,
            std::collections::BTreeMap::from([("claude-acp".parse().unwrap(), config)]),
        )
    }

    #[test]
    fn composer_context_project_skill_cannot_rebind_to_another_projects_same_path() {
        let (tmp, agents) = composer_skill_fixture();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let a = root.join("a");
        let b = root.join("b");
        for (workspace, body) in [(&a, "A"), (&b, "B")] {
            let directory = workspace.join(".claude/skills/review");
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                directory.join("SKILL.md"),
                format!("---\nname: review\n---\n{body}"),
            )
            .unwrap();
        }
        let names = [super::scan_native_skill_commands(&policy, &a, &agents)[0].reference()];
        let resolve = |workspace: &Utf8Path| {
            super::resolve_inline_skills(&names, Some("claude-acp"), workspace, &agents, None)
        };
        assert!(resolve(&a).unwrap()[0].content.ends_with("A"));
        assert!(
            resolve(&b).is_err(),
            "a project selection must not silently read B"
        );
        assert_ne!(
            names[0],
            super::scan_native_skill_commands(&policy, &b, &agents)[0].reference()
        );
        assert!(resolve(&b).is_err());
    }

    #[test]
    fn composer_context_task_scope_survives_worktree_without_rebinding_followups() {
        let (tmp, agents) = composer_skill_fixture();
        let owner = Utf8Path::from_path(tmp.path()).unwrap();
        let checkout = owner.join("worktree");
        for (root, body) in [(owner, "owner"), (checkout.as_path(), "checkout")] {
            let directory = root.join(".claude/skills/review");
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                directory.join("SKILL.md"),
                format!("---\nname: review\n---\n{body}"),
            )
            .unwrap();
        }
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let reference = super::scan_native_skill_commands(&policy, owner, &agents)[0].reference();
        let task = crate::provider::TaskPromptInput {
            inline_skills: vec![reference.clone()],
            ..Default::default()
        };
        let follow_up = format!("〔✦{reference}〕").into();
        let resolve = |mode, project: &str| {
            super::resolve_turn_skills(
                mode,
                &task,
                Some(&follow_up),
                Some("claude-acp"),
                &checkout,
                project,
                &agents,
            )
        };
        use crate::provider::UserPromptRenderMode::{RequirementTask, UserMessage};
        let project = super::project_id(owner);
        assert!(
            resolve(RequirementTask, &project).unwrap()[0]
                .content
                .ends_with("checkout")
        );
        assert!(resolve(RequirementTask, "foreign-project").is_err());
        assert!(resolve(UserMessage, &project).is_err());
    }

    #[test]
    fn composer_context_same_name_skills_keep_the_selected_source_across_rescans() {
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let write = |dir: &str, name: &str, body: &str| {
            let dir = workspace.join(".claude/skills").join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\n---\n{body}"),
            )
            .unwrap();
        };
        let scan = || super::scan_native_skill_commands(&policy, workspace, &agents);
        let resolve = |text| {
            let input = crate::provider::TaskPromptInput {
                inline_skills: super::inline_skill_references(text),
                ..Default::default()
            };
            super::resolve_turn_skills(
                crate::provider::UserPromptRenderMode::RequirementTask,
                &input,
                None,
                Some("claude-acp"),
                workspace,
                &crate::acp::commands::project_id(workspace),
                &agents,
            )
        };
        write("aaa", "other", "A");
        write("zzz", "review", "B");
        scan();
        write("aaa", "review", "A");
        // A name-only reference must never silently select one of two files.
        assert!(resolve("〔✦review〕").is_err());
        let choices = scan();
        assert_eq!(choices.len(), 2);
        let refs = choices
            .iter()
            .map(|item| {
                let value = serde_json::to_value(item).unwrap();
                format!("〔✦review@{}〕", value["skillSource"].as_str().unwrap())
            })
            .collect::<Vec<_>>();
        assert_ne!(refs[0], refs[1]);
        let both = format!("{} {} {}", refs[1], refs[0], refs[1]);
        let selected = resolve(&both).unwrap();
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().all(|s| s.ambiguous));
        assert!(selected[0].content.ends_with("B"));
        assert!(selected[1].content.ends_with("A"));
        write("zzz", "review", "updated B");
        assert!(resolve(&refs[1]).unwrap()[0].content.ends_with("updated B"));
        let roots = super::native_skill_roots(&policy, workspace, tmp.path(), None);
        super::SKILL_LOCATIONS
            .lock()
            .unwrap()
            .retain(|c| c.roots != roots);
        assert!(resolve(&refs[1]).unwrap()[0].content.ends_with("updated B"));
        fs::remove_file(workspace.join(".claude/skills/zzz/SKILL.md")).unwrap();
        assert!(resolve(&refs[1]).is_err());
        assert!(resolve("〔✦review@../../outside〕").is_err());
    }

    #[test]
    fn composer_context_warm_send_detects_new_name_collisions_and_removals() {
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let root = workspace.join(".claude/skills");
        let write = |folder: &str, name: &str| {
            let path = root.join(folder);
            fs::create_dir_all(&path).unwrap();
            fs::write(
                path.join("SKILL.md"),
                format!("---\nname: {name}\n---\n{folder}"),
            )
            .unwrap();
        };
        write("a", "review");
        write("b", "old-name");
        fs::create_dir_all(root.join("namespace")).unwrap();
        let catalog = super::scan_native_skill_commands(&policy, workspace, &agents);
        let names = [catalog
            .iter()
            .find(|r| r.name == "review")
            .unwrap()
            .reference()];
        let resolve = || {
            super::resolve_inline_skills(&names, Some("claude-acp"), workspace, &agents, None)
                .unwrap()
                .remove(0)
        };
        assert!(!resolve().ambiguous);
        write("b", "review");
        assert!(resolve().ambiguous);
        assert!(resolve().content.ends_with("\na"));
        write("b", "different-name");
        assert!(!resolve().ambiguous);
        write("namespace/c", "Review");
        assert!(resolve().ambiguous);
        fs::remove_file(root.join("namespace/c/SKILL.md")).unwrap();
        assert!(!resolve().ambiguous);
    }

    #[test]
    fn composer_context_changed_sibling_cannot_reuse_cached_uniqueness_without_notifications() {
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let root = workspace.join(".claude/skills");
        for name in ["one", "two"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("SKILL.md"), name).unwrap();
        }
        let names = [super::scan_native_skill_commands(&policy, workspace, &agents)[0].reference()];
        #[cfg(windows)]
        {
            let canonical = root.canonicalize().unwrap();
            let mut catalogs = super::SKILL_LOCATIONS.lock().unwrap();
            let catalog = catalogs
                .iter_mut()
                .find(|c| c.roots.iter().any(|r| r.path == canonical))
                .unwrap();
            std::sync::Arc::get_mut(catalog).unwrap().validation.watches = None;
        }
        fs::write(
            root.join("two/SKILL.md"),
            "---
name: one
---
new",
        )
        .unwrap();
        let selected =
            super::resolve_inline_skills(&names, Some("claude-acp"), workspace, &agents, None)
                .unwrap();
        assert!(selected[0].ambiguous);
        assert_eq!(selected[0].content, "one");
    }

    #[test]
    fn composer_context_control_prompts_do_not_resolve_references_from_user_input() {
        use crate::provider::{ConversationPromptInput, UserPromptRenderMode::*};
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let input = ConversationPromptInput {
            display_text: "〔✦missing@./missing〕".into(),
            quotes: vec![],
            role: None,
            workspace_files: vec![],
            context_connections: vec![],
        };
        let resolve = |mode| {
            super::resolve_turn_skills(
                mode,
                &Default::default(),
                Some(&input),
                Some("claude-acp"),
                workspace,
                &crate::acp::commands::project_id(workspace),
                &agents,
            )
        };
        for mode in [RuntimeFinalize, RuntimeRepair] {
            assert!(resolve(mode).unwrap().is_empty());
        }
        assert!(resolve(RuntimeResume).is_err());
    }

    #[test]
    fn composer_context_warm_send_rechecks_selected_document_without_scanning() {
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let namespace = workspace.join(".claude/skills/shared");
        let dir = namespace.join("folder");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("SKILL.md");
        fs::write(&file, "---\nname: review\n---\nold").unwrap();
        let catalog = super::scan_native_skill_commands(&policy, workspace, &agents);
        let names = [catalog[0].reference()];
        let resolve =
            || super::resolve_inline_skills(&names, Some("claude-acp"), workspace, &agents, None);
        let scans = super::SKILL_SCANS.with(|count| count.get());
        fs::write(&file, "---\nname: review\n---\nupdated").unwrap();
        assert!(resolve().unwrap()[0].content.ends_with("updated"));
        assert_eq!(super::SKILL_SCANS.with(|count| count.get()), scans);
        fs::write(namespace.join("SKILL.md"), "parent is now a skill").unwrap();
        assert!(resolve().is_err());
        fs::remove_file(namespace.join("SKILL.md")).unwrap();
        assert!(resolve().is_ok());
        fs::write(file, "---\nname: other\n---\nrenamed").unwrap();
        assert!(resolve().is_err());
    }

    #[test]
    fn composer_context_switching_workspaces_and_removing_link_grants_revalidates_paths() {
        let (tmp, mut agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let target = workspace.join(".other/skills/review");
        let link = workspace.join(".claude/skills/review");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        fs::write(target.join("SKILL.md"), "linked").unwrap();
        crate::skill::symlink::create_link(target.as_std_path(), link.as_std_path());
        if !link.exists() {
            return;
        }
        let mut other = agents.values().next().unwrap().clone();
        other.project_primary_agent_dir = Some(".other".into());
        let id: crate::config::ManagedAgentId = "codex-acp".parse().unwrap();
        agents.insert(id.clone(), other);
        let policy = agents[&"claude-acp"
            .parse::<crate::config::ManagedAgentId>()
            .unwrap()]
            .skill_directory_policy();
        let names = [super::scan_native_skill_commands(&policy, workspace, &agents)[0].reference()];
        let resolve = |workspace: &Utf8Path, agents: &_| {
            super::resolve_inline_skills(&names, Some("claude-acp"), workspace, agents, None)
        };
        assert!(
            resolve(workspace, &agents).unwrap()[0]
                .content
                .ends_with("linked")
        );
        let other_workspace = workspace.join("worktree");
        fs::create_dir_all(&other_workspace).unwrap();
        assert!(resolve(&other_workspace, &agents).is_err());
        let other = agents.remove(&id).unwrap();
        assert!(super::scan_native_skill_commands(&policy, workspace, &agents).is_empty());
        assert!(resolve(workspace, &agents).is_err());
        agents.insert(id, other);
        assert_eq!(
            super::scan_native_skill_commands(&policy, workspace, &agents).len(),
            1
        );
        let replacement = workspace.join(".other/skills/alternate");
        fs::create_dir_all(&replacement).unwrap();
        fs::write(replacement.join("SKILL.md"), "---\nname: review\n---\nnew").unwrap();
        crate::skill::symlink::remove_link_if_points_to(link.as_std_path(), target.as_std_path());
        crate::skill::symlink::create_link(replacement.as_std_path(), link.as_std_path());
        assert!(link.exists());
        assert!(resolve(workspace, &agents).is_err());
        assert_ne!(
            super::scan_native_skill_commands(&policy, workspace, &agents)[0].reference(),
            names[0]
        );
    }

    #[test]
    fn unchanged_skill_catalog_skips_rediscovery_but_tracks_changes() {
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let scan = || super::scan_native_skill_commands(&policy, workspace, &agents);
        let dir = workspace.join(".claude/skills/example");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("SKILL.md");
        fs::write(&file, "---\nname: alpha\ndescription: first\n---\n").unwrap();
        let first = scan();
        assert_eq!(first[0].description, "first");
        let scans = super::SKILL_SCANS.with(|count| count.get());
        assert_eq!(scan(), first);
        assert_eq!(super::SKILL_SCANS.with(|count| count.get()), scans);
        fs::write(&file, "---\nname: alpha\ndescription: revised\n---\n").unwrap();
        assert_eq!(scan()[0].description, "revised");
        let second = workspace.join(".claude/skills/b");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("SKILL.md"), "---\nname: alpha\n---\n").unwrap();
        assert_eq!(scan().len(), 2);
        fs::remove_file(file).unwrap();
        assert_eq!(scan().len(), 1);
    }

    #[test]
    #[ignore = "local filesystem benchmark, run with --ignored --nocapture"]
    fn composer_context_warm_skill_send_benchmark() {
        let (tmp, agents) = composer_skill_fixture();
        let workspace = Utf8Path::from_path(tmp.path()).unwrap();
        let policy = agents.values().next().unwrap().skill_directory_policy();
        let mut previous = 0;
        for count in [1, 512, 1024] {
            for index in previous..count {
                let name = format!("s-{index:04}");
                let dir = workspace.join(".claude/skills").join(&name);
                fs::create_dir_all(&dir).unwrap();
                fs::write(
                    dir.join("SKILL.md"),
                    format!("---\nname: {name}\ndescription: local demo skill\n---\nEXAMPLE\n"),
                )
                .unwrap();
            }
            previous = count;
            let catalog = super::scan_native_skill_commands(&policy, workspace, &agents);
            let task = crate::provider::TaskPromptInput {
                inline_skills: vec![catalog[0].reference()],
                ..Default::default()
            };
            let mut times = Vec::new();
            for _ in 0..5 {
                let start = std::time::Instant::now();
                let sections = super::resolve_turn_skills(
                    crate::provider::UserPromptRenderMode::RequirementTask,
                    &task,
                    None,
                    Some("claude-acp"),
                    workspace,
                    &crate::acp::commands::project_id(workspace),
                    &agents,
                )
                .unwrap();
                times.push(start.elapsed());
                assert!(sections[0].content.contains("EXAMPLE"));
                assert_eq!(
                    sections[0].ambiguous,
                    count > super::MAX_COMMANDS_PER_CATALOG
                );
            }
            times.sort();
            eprintln!("skills={count}, median={:?}, samples={times:?}", times[2]);
        }
    }

    #[test]
    fn advertised_skills_match_only_their_executable_command_spelling() {
        let items = parse_available_commands(&json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                {"name":"review","_meta":{"type":"skill","source":"project"}},
                {"name":"$build"}, {"name":"compact"}, {"name":"review"},
                {"name":"skill:inspect"}, {"name":"disabled", "_meta":{"isSkill":true,"disabled":true}}
            ]
        }))
        .unwrap();
        assert_eq!(items.len(), 6);
        assert!(super::is_native_command("/review now", Some(&items[..1])));
        assert!(super::is_native_command("/SKILL:inspect now", Some(&items)));
        for text in ["/build", "/inspect", "/skill:review", "/disabled"] {
            assert!(!super::is_native_command(text, Some(&items)));
        }
        assert!(super::is_native_command("/review now", Some(&items)));
        assert!(super::is_native_command("/compact", Some(&items)));
    }

    #[test]
    fn parses_and_deduplicates_acp_commands() {
        let commands = parse_available_commands(&json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                {
                    "name": "ckm:design",
                    "description": "Design assets",
                    "input": { "hint": "topic" }
                },
                {
                    "name": "/CKM:DESIGN",
                    "description": "duplicate"
                },
                {
                    "command": "review.fix-v2",
                    "hint": "path"
                },
                {
                    "name": "测试",
                    "description": "Unicode skill"
                },
                {
                    "name": "invalid command"
                }
            ]
        }))
        .unwrap();

        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0].name, "ckm:design");
        assert_eq!(commands[0].input_hint.as_deref(), Some("topic"));
        assert_eq!(commands[1].name, "review.fix-v2");
        assert_eq!(commands[1].input_hint.as_deref(), Some("path"));
        assert_eq!(commands[2].name, "测试");
    }

    #[test]
    fn ignores_non_command_updates() {
        assert!(
            parse_available_commands(&json!({
                "sessionUpdate": "usage_update",
                "availableCommands": []
            }))
            .is_none()
        );
    }

    #[test]
    fn catalog_identity_is_agent_and_project_id() {
        let workspace = project_id(Utf8Path::new("D:/Projects/Example/../Example"));
        assert_eq!(
            catalog_key("codex-acp", &workspace),
            format!("codex-acp\n{workspace}")
        );
    }

    #[test]
    fn codex_catalog_merges_codex_and_agents_skills_after_acp_commands() {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        for (root, name, description) in [
            (
                home.path().join(".agents/skills"),
                "agent-browser",
                "Browse",
            ),
            (home.path().join(".codex/skills"), "openai-docs", "Docs"),
            (
                workspace.path().join(".codex/skills"),
                "review",
                "Skill duplicate",
            ),
        ] {
            let skill_dir = root.join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {description}\n---\n"),
            )
            .unwrap();
        }
        let workspace = camino::Utf8PathBuf::from_path_buf(workspace.path().to_path_buf()).unwrap();
        let policy = shared_skill_policy(".codex", &[".agents"]);
        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            vec![AcpCommandItem {
                name: "review".to_string(),
                description: "ACP review".to_string(),
                input_hint: Some("instructions".to_string()),
                skill_source: None,
                reported_skill: None,
            }],
            &Default::default(),
        );

        assert_eq!(commands.len(), 4);
        assert_eq!(commands.iter().filter(|c| c.name == "review").count(), 2);
        assert_eq!(commands[0].name, "review");
        assert_eq!(commands[0].description, "ACP review");
        assert!(
            commands
                .iter()
                .any(|command| command.name == "agent-browser")
        );
        assert!(commands.iter().any(|command| command.name == "openai-docs"));
    }

    #[test]
    fn split_directory_policy_reads_the_correct_global_and_project_roots() {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        for (root, name) in [
            (home.path().join(".pi/agent/skills"), "global-primary"),
            (workspace.path().join(".pi/skills"), "project-primary"),
            (home.path().join(".agents/skills"), "global-compatible"),
            (
                workspace.path().join(".agents/skills"),
                "project-compatible",
            ),
            (home.path().join(".pi/skills"), "wrong-global-root"),
            (
                workspace.path().join(".pi/agent/skills"),
                "wrong-project-root",
            ),
        ] {
            let skill_dir = root.join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test\n---\n"),
            )
            .unwrap();
        }
        let workspace = camino::Utf8PathBuf::from_path_buf(workspace.path().to_path_buf()).unwrap();
        let policy = AgentSkillDirectoryPolicy {
            global: AgentSkillDirectoryScopePolicy {
                write_dir_names: vec![".pi/agent".to_string()],
                read_dir_names: vec![".pi/agent".to_string(), ".agents".to_string()],
            },
            project: AgentSkillDirectoryScopePolicy {
                write_dir_names: vec![".pi".to_string()],
                read_dir_names: vec![".pi".to_string(), ".agents".to_string()],
            },
        };

        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            Vec::new(),
            &Default::default(),
        );
        let names = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect::<BTreeSet<_>>();

        assert_eq!(
            names,
            BTreeSet::from([
                "global-primary",
                "project-primary",
                "global-compatible",
                "project-compatible",
            ])
        );
    }

    #[test]
    fn duplicate_skill_menu_entries_keep_both_sources_in_priority_order() {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        for (root, folder, description) in [
            (
                home.path().join(".codex/skills"),
                "primary-version",
                "Primary directory",
            ),
            (
                home.path().join(".agents/skills"),
                "compatible-version",
                "Compatible directory",
            ),
        ] {
            let skill_dir = root.join(folder);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: duplicate-skill\ndescription: {description}\n---\n"),
            )
            .unwrap();
        }
        let workspace = camino::Utf8PathBuf::from_path_buf(workspace.path().to_path_buf()).unwrap();
        let policy = shared_skill_policy(".codex", &[".agents"]);

        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            Vec::new(),
            &Default::default(),
        );

        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].name, "duplicate-skill");
        assert_eq!(commands[0].description, "Primary directory");
        assert_eq!(commands[1].description, "Compatible directory");
        assert_ne!(commands[0].skill_source, commands[1].skill_source);
    }

    #[test]
    fn duplicate_skill_menu_priority_is_directory_then_entity() {
        let candidate =
            |directory_priority, link_priority, path: &str| NativeSkillCommandCandidate {
                file: std::path::PathBuf::from(path).join(crate::config::SKILL_FILE_NAME),
                command: AcpCommandItem {
                    name: "duplicate-skill".to_string(),
                    description: path.to_string(),
                    input_hint: None,
                    skill_source: None,
                    reported_skill: None,
                },
                directory_priority,
                link_priority,
                root_priority: directory_priority * 2,
                path_key: path.into(),
                ambiguous: false,
            };
        let primary_entity = candidate(0, 0, "primary-entity");
        let primary_link = candidate(0, 1, "primary-link");
        let compatible_entity = candidate(1, 0, "compatible-entity");
        let compatible_link = candidate(1, 1, "compatible-link");

        assert!(native_skill_candidate_order(&primary_entity, &primary_link).is_lt());
        assert!(native_skill_candidate_order(&primary_link, &compatible_entity).is_lt());
        assert!(native_skill_candidate_order(&compatible_entity, &compatible_link).is_lt());
    }

    #[test]
    fn claude_catalog_does_not_read_agents_compatibility_directory() {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        for (root, name) in [
            (workspace.path().join(".claude/skills"), "claude-skill"),
            (workspace.path().join(".agents/skills"), "shared-skill"),
        ] {
            let skill_dir = root.join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test\n---\n"),
            )
            .unwrap();
        }
        let workspace = camino::Utf8PathBuf::from_path_buf(workspace.path().to_path_buf()).unwrap();
        let policy = shared_skill_policy(".claude", &[]);

        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            Vec::new(),
            &Default::default(),
        );

        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "claude-skill");
    }

    #[test]
    fn native_skill_scan_follows_managed_skill_links() {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let source = workspace.path().join(".gold-band/skills/linked-skill");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("SKILL.md"),
            "---\nname: linked-skill\ndescription: Linked\n---\n",
        )
        .unwrap();
        let target = workspace.path().join(".codex/skills/linked-skill");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        crate::skill::symlink::create_link(&source, &target);
        if !target.exists() {
            return;
        }
        let alias = target.with_file_name("another-alias");
        crate::skill::symlink::create_link(&source, &alias);
        assert!(alias.exists());
        let workspace = camino::Utf8PathBuf::from_path_buf(workspace.path().to_path_buf()).unwrap();
        let policy = shared_skill_policy(".codex", &[".agents"]);

        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            Vec::new(),
            &Default::default(),
        );

        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "linked-skill");
        let prefix = super::project_skill_prefix(&super::project_id(&workspace));
        assert_eq!(
            commands[0].skill_source,
            Some(format!("{prefix}/.gold-band/skills/linked-skill"))
        );
    }

    #[test]
    fn persisted_catalog_without_project_id_is_discarded() {
        let error = serde_json::from_value::<AcpCommandCatalog>(json!({
            "agentType": "codex-acp",
            "workspaceKey": "D:/workspace",
            "commands": [{ "name": "review", "description": "Review" }],
            "updatedAt": "2026-07-24 12:00:00"
        }))
        .unwrap_err();

        assert!(error.to_string().contains("projectId"));
    }

    #[test]
    fn rescanning_from_raw_acp_commands_removes_deleted_skills() {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let skill_dir = workspace.path().join(".agents/skills/temporary-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: temporary-skill\ndescription: Temporary\n---\n",
        )
        .unwrap();
        let workspace = camino::Utf8PathBuf::from_path_buf(workspace.path().to_path_buf()).unwrap();
        let policy = shared_skill_policy(".codex", &[".agents"]);

        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            Vec::new(),
            &Default::default(),
        );
        assert_eq!(commands.len(), 1);

        fs::remove_dir_all(skill_dir).unwrap();
        let commands = merge_native_skill_commands_at_home(
            &policy,
            &workspace,
            home.path(),
            Vec::new(),
            &Default::default(),
        );
        assert!(commands.is_empty());
    }
}
