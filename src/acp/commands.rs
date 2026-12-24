use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use camino::Utf8Path;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{
    AgentSkillDirectoryPolicy, GOLD_BAND_DIR_NAME, ManagedAgentConfig, ManagedAgentId,
    SKILL_FILE_NAME, SkillSource,
};
use crate::skill::{inventory_skill_root, read_inventory_meta};
use crate::storage::GoldBandPaths;

pub const MAX_COMMANDS_PER_CATALOG: usize = 512;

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
    pub cwd_scope: String,
    pub config_fingerprint: String,
    pub acp_commands: Vec<AcpCommandItem>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpCommandCatalogVm {
    pub agent_type: String,
    pub project_id: String,
    pub acp_commands: Option<Vec<AcpCommandItem>>,
    pub skill_commands: Vec<AcpCommandItem>,
    pub updated_at: Option<String>,
}

pub type CommandObservation = Result<Option<Vec<AcpCommandItem>>, crate::config::DiagnosticError>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeSkillRoot {
    base: PathBuf,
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
}

// Keep only discovery paths, never file contents or link grants. Rebuild the actual
// roots on each send. A changed root (including its directory timestamp) is a miss.
struct SkillLocations {
    roots: Vec<NativeSkillRoot>,
    paths: BTreeMap<String, (usize, PathBuf)>,
}
const MAX_SKILL_CATALOGS: usize = 8;
#[cfg(test)]
thread_local! {
    static SKILL_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
static SKILL_LOCATIONS: Mutex<VecDeque<SkillLocations>> = Mutex::new(VecDeque::new());

fn selected_locations(
    roots: &[NativeSkillRoot],
    names: &[String],
) -> Option<Vec<(usize, PathBuf)>> {
    let catalogs = SKILL_LOCATIONS.lock().ok()?;
    let catalog = catalogs.iter().find(|entry| entry.roots == roots)?;
    names
        .iter()
        .map(|name| catalog.paths.get(name).cloned())
        .collect()
}

fn remember_locations(roots: &[NativeSkillRoot], candidates: &[NativeSkillCommandCandidate]) {
    let mut paths = BTreeMap::new();
    for candidate in candidates {
        paths
            .entry(candidate.command.reference())
            .or_insert_with(|| (candidate.root_priority, candidate.path_key.clone()));
        if paths.len() == MAX_COMMANDS_PER_CATALOG {
            break;
        }
    }
    if let Ok(mut catalogs) = SKILL_LOCATIONS.lock() {
        catalogs.retain(|entry| entry.roots != roots);
        catalogs.push_front(SkillLocations {
            roots: roots.to_vec(),
            paths,
        });
        catalogs.truncate(MAX_SKILL_CATALOGS);
    }
}

pub fn project_id(workspace: &Utf8Path) -> String {
    GoldBandPaths::new(workspace.to_path_buf()).project_id
}

pub fn catalog_key(agent_type: &str, project_id: &str) -> String {
    format!("{}\n{}", agent_type.trim(), project_id.trim())
}

pub fn parse_available_commands(update: &Value) -> CommandObservation {
    project_command_rows(update, |_, parsed| parsed)
}

/// Keep wire-format rows in Timeline while applying the same filtering,
/// duplicate and empty-observation rules as Doctor and live catalogs.
pub(crate) fn project_command_rows<T>(
    update: &Value,
    project: impl Fn(&Value, AcpCommandItem) -> T,
) -> Result<Option<Vec<T>>, crate::config::DiagnosticError> {
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("available_commands_update") {
        return Ok(None);
    }
    let invalid = || crate::config::DiagnosticError {
        code: "acp.invalid-commands".into(),
        params: serde_json::json!({}),
        raw: None,
    };
    let commands = update
        .get("availableCommands")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut names = BTreeSet::new();
    let parsed: Vec<_> = commands
        .iter()
        .filter_map(|raw| {
            let parsed = parse_command(raw)?;
            names
                .insert(parsed.name.to_ascii_lowercase())
                .then(|| project(raw, parsed))
        })
        .take(MAX_COMMANDS_PER_CATALOG)
        .collect();
    if !commands.is_empty() && parsed.is_empty() {
        return Err(invalid());
    }
    Ok(Some(parsed))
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
            Some(source) => !native_names.contains(&name) && sources.insert(source.clone()),
            None => native_names.insert(name),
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
    let candidates = native_skill_candidates(policy, workspace, home, configured_agents, None);
    merge_command_sources(
        commands,
        candidates.into_iter().map(|item| item.command).collect(),
    )
}

fn native_skill_candidates(
    policy: &AgentSkillDirectoryPolicy,
    workspace: &Utf8Path,
    home: &Path,
    configured_agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
    selected: Option<&[String]>,
) -> Vec<NativeSkillCommandCandidate> {
    // Enumerate only the receiver's roots. An explicit sync can target an inventory leaf
    // owned by *another* configured agent, but does not expose that agent's other Skills.
    let roots = native_skill_roots(policy, workspace.as_std_path(), home);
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
            .map(|((priority, path), name)| {
                let root = roots.iter().find(|r| r.root_priority == *priority)?;
                let parent = path.parent()?;
                if parent != root.path
                    && (parent.parent() != Some(root.path.as_path())
                        || is_link_path(parent)
                        || !is_namespace(parent))
                {
                    return None;
                }
                let entry = native_skill_leaf(root, path, &|p| allows_link(root, p))?;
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
    for root in &roots {
        scan_native_skill_root(
            root,
            &root.path,
            &|p| allows_link(root, p),
            true,
            &mut skill_commands,
        );
    }
    skill_commands.sort_by(native_skill_candidate_order);
    let mut files = BTreeSet::new();
    skill_commands.retain(|entry| files.insert(entry.file.clone()));
    remember_locations(&roots, &skill_commands);
    skill_commands
}

pub(crate) const INLINE_SKILL_TITLE: &str = "Skill: ";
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

pub(crate) fn turn_skill_sections(
    mode: crate::provider::UserPromptRenderMode,
    task: &crate::provider::TaskPromptInput,
    input: Option<&crate::provider::ConversationPromptInput>,
    provider: Option<&str>,
    workspace: &Utf8Path,
    agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
) -> anyhow::Result<Vec<crate::provider::PromptHiddenSection>> {
    if mode == crate::provider::UserPromptRenderMode::RequirementTask {
        return inline_skill_sections(&task.inline_skills, provider, workspace, agents);
    }
    let references = input
        .map(|i| inline_skill_references(&i.display_text))
        .unwrap_or_default();
    inline_skill_sections(&references, provider, workspace, agents)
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
pub(crate) fn inline_skill_sections(
    names: &[String],
    provider: Option<&str>,
    workspace: &Utf8Path,
    agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
) -> anyhow::Result<Vec<crate::provider::PromptHiddenSection>> {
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
    resolve_inline_skill_sections(
        names,
        native_skill_candidates(
            &config.skill_directory_policy(),
            workspace,
            &home,
            agents,
            Some(names),
        ),
    )
}

fn resolve_inline_skill_sections(
    names: &[String],
    candidates: Vec<NativeSkillCommandCandidate>,
) -> anyhow::Result<Vec<crate::provider::PromptHiddenSection>> {
    use std::io::Read;
    const MAX_SKILL_CONTEXT_BYTES: u64 = 128 * 1024;
    let mut budget = MAX_SKILL_CONTEXT_BYTES;
    let mut by_reference = BTreeMap::new();
    let mut by_name = BTreeMap::new();
    for candidate in &candidates {
        by_reference.insert(candidate.command.reference(), &candidate.file);
        by_name
            .entry(candidate.command.name.as_str())
            .and_modify(|file| *file = None)
            .or_insert(Some(&candidate.file));
    }
    let mut seen = BTreeSet::new();
    let mut sections = Vec::new();
    for reference in names {
        let name = skill_reference_name(reference).unwrap_or(reference);
        let unavailable = || InlineSkillError::Unavailable(name.to_owned());
        // A bare name is only resolvable when unique in a fresh discovery.
        let file = if name == reference {
            by_name.get(name).copied().flatten()
        } else {
            by_reference.get(reference).copied()
        }
        .ok_or_else(unavailable)?;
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
        sections.push(crate::provider::PromptHiddenSection {
            title: format!("{INLINE_SKILL_TITLE}{reference}"),
            content: format!("〔✦{reference}〕\n{content}"),
        });
    }
    Ok(sections)
}

fn native_skill_roots(
    policy: &AgentSkillDirectoryPolicy,
    workspace: &Path,
    home: &Path,
) -> Vec<NativeSkillRoot> {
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
) {
    #[cfg(test)]
    SKILL_SCANS.with(|count| count.set(count.get() + 1));
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(candidate) = native_skill_leaf(root, &path, allows_link) {
            commands.push(candidate);
        } else if allow_namespace
            && entry.file_type().is_ok_and(|ty| ty.is_dir())
            && !is_link_path(&path)
            && is_namespace(&path)
        {
            scan_native_skill_root(root, &path, allows_link, false, commands);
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
    allows_link: &impl Fn(&Path) -> bool,
) -> Option<NativeSkillCommandCandidate> {
    let is_link = is_link_path(path);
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
        directory,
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
            let scope = if root.source == SkillSource::Global {
                "~"
            } else {
                "."
            };
            let path = relative.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
            format!("{scope}/{path}")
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
        },
        directory_priority: root.directory_priority,
        link_priority: usize::from(is_link),
        root_priority: root.root_priority,
        path_key: path.to_owned(),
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
    })
}

fn is_command_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '.' | '_' | ':' | '-')
}

/// A restored session may send its first prompt before available_commands_update.
/// Match a complete command token, never paths, inline Skill markers or prose.
pub(crate) fn is_native_command(text: &str, available: Option<&[AcpCommandItem]>) -> bool {
    let Some(rest) = text.strip_prefix('/') else {
        return false;
    };
    let name = rest
        .split_once(char::is_whitespace)
        .map_or(rest, |(token, _)| token);
    !name.is_empty()
        && name.chars().all(is_command_char)
        && !text.contains("〔✦")
        && available.is_none_or(|items| {
            items
                .iter()
                .any(|item| item.skill_source.is_none() && item.name.eq_ignore_ascii_case(name))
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
        .unwrap()
        .unwrap();
        for text in ["/compact", "/compact focus", "/COMPACT"] {
            assert!(is_native_command(text, None));
            assert!(is_native_command(text, Some(&commands)));
        }
        for text in [
            "",
            "/",
            "see /compact",
            "/compact/foo",
            "/compact 〔✦review〕",
        ] {
            assert!(!is_native_command(text, None));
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
            super::turn_skill_sections(
                crate::provider::UserPromptRenderMode::RequirementTask,
                &input,
                None,
                Some("claude-acp"),
                workspace,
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
        assert!(selected[0].content.ends_with("B"));
        assert!(selected[1].content.ends_with("A"));
        write("zzz", "review", "updated B");
        assert!(resolve(&refs[1]).unwrap()[0].content.ends_with("updated B"));
        let roots = super::native_skill_roots(&policy, workspace.as_std_path(), tmp.path());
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
            || super::inline_skill_sections(&names, Some("claude-acp"), workspace, &agents);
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
            super::inline_skill_sections(&names, Some("claude-acp"), workspace, agents)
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
        assert!(resolve(workspace, &agents).is_err());
        agents.insert(id, other);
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
                let sections = super::turn_skill_sections(
                    crate::provider::UserPromptRenderMode::RequirementTask,
                    &task,
                    None,
                    Some("claude-acp"),
                    workspace,
                    &agents,
                )
                .unwrap();
                times.push(start.elapsed());
                assert!(sections[0].content.contains("EXAMPLE"));
            }
            times.sort();
            eprintln!("skills={count}, median={:?}, samples={times:?}", times[2]);
        }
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
        .unwrap()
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
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn only_an_explicit_empty_array_clears_commands() {
        for commands in [json!(null), json!(false), json!([{"name":"two words"}])] {
            let result = parse_available_commands(
                &json!({"sessionUpdate":"available_commands_update","availableCommands":commands}),
            );
            assert_eq!(result.unwrap_err().code, "acp.invalid-commands");
        }
        assert!(
            parse_available_commands(&json!({"sessionUpdate":"available_commands_update"}))
                .is_err()
        );
        assert_eq!(
            parse_available_commands(
                &json!({"sessionUpdate":"available_commands_update","availableCommands":[]})
            )
            .unwrap(),
            Some(vec![])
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
            }],
            &Default::default(),
        );

        assert_eq!(commands.len(), 3);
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
                },
                directory_priority,
                link_priority,
                root_priority: directory_priority * 2,
                path_key: path.into(),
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
        assert_eq!(
            commands[0].skill_source.as_deref(),
            Some("./.gold-band/skills/linked-skill")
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
